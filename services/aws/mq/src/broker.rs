//! Brokers and their users.

use crate::catalog::{self, ACTIVEMQ, RABBITMQ};
use crate::config::revision_of;
use crate::{
    account_region, bad, conflict, not_found, paged, shown, str_of, tags, State, BROKER,
    CONFIGURATION,
};
use mcle_engine_dbserver::{BrokerUser, DbServers, Engine, Spec};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{CloudError, OpInput, RequestContext, SandboxId};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const MAX_USERS: usize = 250;

/// Container port, URI scheme with and without TLS, and the port AWS reports.
const ACTIVEMQ_ENDPOINTS: [(u16, &str, &str, u16); 5] = [
    (61616, "tcp", "ssl", 61617),
    (5672, "amqp", "amqp+ssl", 5671),
    (61613, "stomp", "stomp+ssl", 61614),
    (1883, "mqtt", "mqtt+ssl", 8883),
    (61614, "ws", "wss", 61619),
];
const ACTIVEMQ_CONSOLE: u16 = 8161;
const RABBITMQ_CONSOLE: u16 = 15672;

fn engine_of(broker: &Value) -> Engine {
    if broker["engineType"] == RABBITMQ {
        Engine::Rabbitmq
    } else {
        Engine::Activemq
    }
}

fn server_key(ctx: &RequestContext, id: &str) -> String {
    let (account, region) = account_region(ctx);
    format!("{}/mq/{account}/{region}/{id}", ctx.sandbox.0)
}

fn check_password(password: &str) -> Result<(), CloudError> {
    let mut distinct: Vec<char> = password.chars().collect();
    distinct.sort_unstable();
    distinct.dedup();
    let ok = (12..=250).contains(&password.len())
        && distinct.len() >= 4
        && !password.contains([',', ':', '='])
        && !password.chars().any(char::is_control);
    ok.then_some(()).ok_or_else(|| {
        bad(
            "A password has at least 12 characters, at least 4 different ones, and no commas, \
             colons or equal signs.",
        )
    })
}

fn check_username(engine: &str, name: &str) -> Result<(), CloudError> {
    let ok = (2..=100).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
        && !(engine == RABBITMQ && name == "guest");
    ok.then_some(())
        .ok_or_else(|| bad(format!("{name:?} is not a valid user name.")))
}

/// A user as stored, from a request.
fn user_of(engine: &str, name: &str, request: &Value) -> Result<Value, CloudError> {
    check_username(engine, name)?;
    let password = str_of(request, "password");
    check_password(password)?;
    let groups = request["groups"].as_array().cloned().unwrap_or_default();
    let valid = groups.len() <= 20
        && groups
            .iter()
            .all(|g| g.as_str().is_some_and(|g| check_username("", g).is_ok()));
    if !valid {
        return Err(bad("groups holds at most 20 valid group names."));
    }
    if request["replicationUser"] == true {
        return Err(bad("Data replication users are not supported."));
    }
    let console = request["consoleAccess"].as_bool().unwrap_or(false);
    Ok(json!({"password": password, "groups": groups, "consoleAccess": console}))
}

/// The users a broker serves now: those awaiting creation are not there yet.
fn active_users(broker: &Value) -> Vec<BrokerUser> {
    broker["_users"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, u)| u["_pending"] != "CREATE")
        .map(|(name, u)| BrokerUser {
            name: name.clone(),
            password: str_of(u, "password").to_string(),
            groups: u["groups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|g| g.as_str().map(str::to_string))
                .collect(),
            console: u["consoleAccess"] == true,
        })
        .collect()
}

/// The broker after a reboot: pending settings and users take effect.
fn apply_pending(body: &mut Value) {
    for (pending, current) in [
        ("pendingEngineVersion", "engineVersion"),
        ("pendingHostInstanceType", "hostInstanceType"),
        ("pendingSecurityGroups", "securityGroups"),
    ] {
        if let Some(v) = body.as_object_mut().and_then(|o| o.remove(pending)) {
            body[current] = v;
        }
    }
    if let Some(logs) = body["logs"]
        .as_object_mut()
        .and_then(|o| o.remove("pending"))
    {
        for k in ["general", "audit"] {
            if !logs[k].is_null() {
                body["logs"][k] = logs[k].clone();
            }
        }
    }
    if !body["configurations"]["pending"].is_null() {
        let next = body["configurations"]["pending"].take();
        let old = body["configurations"]["current"].take();
        body["configurations"]["current"] = next;
        if let Some(history) = body["configurations"]["history"].as_array_mut() {
            history.push(old);
        }
        body["configurations"]
            .as_object_mut()
            .and_then(|o| o.remove("pending"));
    }
    if let Some(users) = body["_users"].as_object_mut() {
        users.retain(|_, u| u["_pending"] != "DELETE");
        for u in users.values_mut() {
            if let Some(next) = u.as_object_mut().and_then(|o| o.remove("_next")) {
                *u = next;
            }
            u.as_object_mut().and_then(|o| o.remove("_pending"));
        }
    }
}

/// Where clients reach a broker, as `brokerInstances` reports it.
fn instances(body: &Value) -> Value {
    let arn = str_of(body, "brokerArn");
    let region = arn.split(':').nth(3).unwrap_or_default();
    let id = str_of(body, "brokerId");
    let rabbit = body["engineType"] == RABBITMQ;
    let local = body.get("_local");
    let port = |p: u16| local.and_then(|l| l["ports"][p.to_string()].as_u64());
    let count = match str_of(body, "deploymentMode") {
        "ACTIVE_STANDBY_MULTI_AZ" => 2,
        _ => 1,
    };
    let list: Vec<Value> = (1..=count)
        .map(|n| {
            let host = local.map(|l| str_of(l, "host").to_string());
            let (console, endpoints, ip) = match host {
                Some(host) => {
                    let endpoints: Vec<String> = if rabbit {
                        vec![format!("amqp://{host}:{}", l_port(local))]
                    } else {
                        ACTIVEMQ_ENDPOINTS
                            .iter()
                            .filter_map(|(c, scheme, ..)| {
                                port(*c)
                                    .or_else(|| (*c == 61616).then(|| l_port(local)))
                                    .map(|p| format!("{scheme}://{host}:{p}"))
                            })
                            .collect()
                    };
                    let console = port(if rabbit {
                        RABBITMQ_CONSOLE
                    } else {
                        ACTIVEMQ_CONSOLE
                    })
                    .map(|p| format!("http://{host}:{p}"));
                    (console, endpoints, host)
                }
                None if rabbit => {
                    let host = format!("{id}.mq.{region}.on.aws");
                    (
                        Some(format!("https://{host}")),
                        vec![format!("amqps://{host}:5671")],
                        format!("10.0.0.{n}"),
                    )
                }
                None => {
                    let host = format!("{id}-{n}.mq.{region}.amazonaws.com");
                    (
                        Some(format!("https://{host}:8162")),
                        ACTIVEMQ_ENDPOINTS
                            .iter()
                            .map(|(_, _, tls, p)| format!("{tls}://{host}:{p}"))
                            .collect(),
                        format!("10.0.0.{n}"),
                    )
                }
            };
            let mut instance = json!({"endpoints": endpoints, "ipAddress": ip});
            if let Some(c) = console {
                instance["consoleURL"] = json!(c);
            }
            instance
        })
        .collect();
    json!(list)
}

fn l_port(local: Option<&Value>) -> u64 {
    local.and_then(|l| l["port"].as_u64()).unwrap_or_default()
}

impl State {
    pub(crate) fn broker(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<CrudRecord, CloudError> {
        let id = input.param("BrokerId").unwrap_or_default();
        self.record(ctx, BROKER, id)
            .ok_or_else(|| not_found(format!("Broker {id} does not exist.")))
    }

    /// The configuration reference of a request, checked against what the broker can run.
    fn configuration_id(
        &self,
        ctx: &RequestContext,
        reference: &Value,
        engine: &str,
    ) -> Result<Value, CloudError> {
        let id = str_of(reference, "id");
        let record = self.configuration(ctx, id)?;
        if record.body["engineType"] != engine {
            return Err(bad(format!("Configuration {id} is not for {engine}.")));
        }
        let revision = reference["revision"]
            .as_i64()
            .or_else(|| record.body["latestRevision"]["revision"].as_i64())
            .unwrap_or(1);
        if revision_of(&record, revision).is_none() {
            return Err(not_found(format!(
                "Configuration {id} has no revision {revision}."
            )));
        }
        let broker = if engine == RABBITMQ {
            Engine::Rabbitmq
        } else {
            Engine::Activemq
        };
        if DbServers::of(&self.host).active(broker) && !Self::is_default_data(&record, revision) {
            return Err(bad(format!(
                "MCLE does not apply configurations to a running broker: revision {revision} of \
                 {id} changes the default, which --sidecars cannot honour."
            )));
        }
        Ok(json!({"id": id, "revision": revision}))
    }

    fn new_broker(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<(String, Value, bool), CloudError> {
        let name = str_of(b, "brokerName");
        let valid = (1..=50).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
        if !valid {
            return Err(bad(
                "brokerName must be 1 to 50 letters, digits, hyphens or underscores.",
            ));
        }
        let engine = catalog::engine(str_of(b, "engineType"))?;
        let version = catalog::version(engine, b["engineVersion"].as_str())?;
        let mode = str_of(b, "deploymentMode");
        if !catalog::deployment_modes(engine).contains(&mode) {
            return Err(bad(format!(
                "deploymentMode for {engine} is one of: {}.",
                catalog::deployment_modes(engine).join(", ")
            )));
        }
        let class = str_of(b, "hostInstanceType");
        if !catalog::instance_types(engine).contains(&class) {
            return Err(bad(format!(
                "hostInstanceType {class:?} is not supported for {engine}."
            )));
        }
        let Some(public_access) = b["publiclyAccessible"].as_bool() else {
            return Err(bad("publiclyAccessible is required."));
        };
        if !matches!(str_of(b, "authenticationStrategy"), "" | "SIMPLE")
            || !b["ldapServerMetadata"].is_null()
        {
            return Err(bad("Only SIMPLE authentication is supported."));
        }
        if !matches!(str_of(b, "dataReplicationMode"), "" | "NONE")
            || !b["dataReplicationPrimaryBrokerArn"].is_null()
        {
            return Err(bad("Cross-Region data replication is not supported."));
        }
        let requested = b["users"].as_array().cloned().unwrap_or_default();
        if requested.is_empty() || requested.len() > MAX_USERS {
            return Err(bad("users must list from 1 to 250 users."));
        }
        if engine == RABBITMQ && requested.len() != 1 {
            return Err(bad("A RabbitMQ broker is created with exactly one user."));
        }
        let mut users = Map::new();
        for u in &requested {
            let name = str_of(u, "username");
            let user = user_of(engine, name, u)?;
            if users.insert(name.to_string(), user).is_some() {
                return Err(bad(format!("The user {name} is listed twice.")));
            }
        }
        let tags = tags(&b["tags"], Map::new())?;
        let storage = match b["storageType"].as_str() {
            Some(s) => s.to_ascii_uppercase(),
            None if engine == ACTIVEMQ => "EFS".into(),
            None => "EBS".into(),
        };
        if !(storage == "EBS" || storage == "EFS" && engine == ACTIVEMQ) {
            return Err(bad(format!(
                "storageType {storage} is not valid for {engine}."
            )));
        }

        let _guard = self.lock();
        let token = str_of(b, "creatorRequestId");
        let all = self.records(ctx, BROKER);
        if let Some(same) = all.iter().find(|r| r.body["brokerName"] == name) {
            if !token.is_empty() && same.body["_request"] == token {
                return Ok((
                    str_of(&same.body, "brokerId").to_string(),
                    same.body.clone(),
                    false,
                ));
            }
            return Err(conflict(format!("Broker {name} already exists.")));
        }
        let (account, region) = account_region(ctx);
        let id = format!("b-{}", self.host.ids.uuid());
        let configuration = match &b["configuration"] {
            Value::Null => None,
            c => Some(self.configuration_id(ctx, c, engine)?),
        };
        let configuration = match configuration {
            Some(c) => c,
            None => {
                let made = self.new_configuration(
                    ctx,
                    &format!("{name}-{id}-configuration"),
                    engine,
                    version,
                    json!({}),
                    Some(&id),
                    str_of(b, "engineType"),
                )?;
                json!({"id": made, "revision": 1})
            }
        };
        let strings = |k: &str, default: Value| match &b[k] {
            Value::Null => default,
            v => v.clone(),
        };
        let mut body = json!({
            "brokerId": id,
            "brokerArn": format!("arn:aws:mq:{region}:{account}:broker:{name}:{id}"),
            "brokerName": name,
            "brokerState": "CREATION_IN_PROGRESS",
            "engineType": engine,
            "engineVersion": version,
            "deploymentMode": mode,
            "hostInstanceType": class,
            "publiclyAccessible": public_access,
            "authenticationStrategy": "SIMPLE",
            "autoMinorVersionUpgrade": b["autoMinorVersionUpgrade"].as_bool().unwrap_or(false),
            "storageType": storage,
            "created": self.now(),
            "configurations": {"current": configuration, "history": []},
            "logs": {
                "general": b["logs"]["general"].as_bool().unwrap_or(false),
                "generalLogGroup": format!("/aws/amazonmq/broker/{id}/general"),
            },
            "encryptionOptions": strings("encryptionOptions", json!({"useAwsOwnedKey": true})),
            "maintenanceWindowStartTime": strings(
                "maintenanceWindowStartTime",
                json!({"dayOfWeek": "SUNDAY", "timeOfDay": "03:00", "timeZone": "UTC"}),
            ),
            "securityGroups": strings("securityGroups", json!([])),
            "subnetIds": strings("subnetIds", json!([])),
            "tags": tags,
            "_users": users,
            "_spelled": str_of(b, "engineType"),
            "_request": token,
            "_token": self.host.ids.alnum(16),
        });
        if engine == ACTIVEMQ {
            body["logs"]["audit"] = json!(b["logs"]["audit"].as_bool().unwrap_or(false));
            body["logs"]["auditLogGroup"] = json!(format!("/aws/amazonmq/broker/{id}/audit"));
        } else if b["logs"]["audit"] == true {
            return Err(bad("Audit logs are only for ActiveMQ brokers."));
        }
        self.insert(ctx, BROKER, &id, body.clone())?;
        Ok((id, body, true))
    }

    /// Starts the broker's server, if there is a backend for it, and notes where it is.
    async fn start(
        self: &Arc<Self>,
        ctx: &RequestContext,
        id: &str,
        broker: &Value,
    ) -> Result<Option<Value>, String> {
        let servers = DbServers::of(&self.host);
        let engine = engine_of(broker);
        let key = server_key(ctx, id);
        let users = active_users(broker);
        let mut spec = Spec::new(engine).version(str_of(broker, "engineVersion"));
        spec = match engine {
            Engine::Rabbitmq => {
                let first = users.first().ok_or("the broker has no user")?;
                spec.user(first.name.clone())
                    .password(first.password.clone())
                    .with_ports(&[RABBITMQ_CONSOLE])
            }
            _ => {
                let mut ports: Vec<u16> = ACTIVEMQ_ENDPOINTS[1..].iter().map(|e| e.0).collect();
                ports.push(ACTIVEMQ_CONSOLE);
                spec.with_ports(&ports)
            }
        };
        let Some(server) = servers.ensure(&key, &spec).await? else {
            return Ok(None);
        };
        if engine == Engine::Activemq {
            if let Err(e) = servers.set_activemq_users(&key, &users).await {
                servers.release(&key).await;
                return Err(e);
            }
        }
        self.watch(&ctx.sandbox, ctx, id, str_of(broker, "_token"), &key);
        let ports: Map<String, Value> = servers
            .ports(&key)
            .into_iter()
            .map(|(c, h)| (c.to_string(), json!(h)))
            .collect();
        Ok(Some(
            json!({"host": server.host, "port": server.port, "ports": ports}),
        ))
    }

    /// Stops the server once the broker is gone, as after a sandbox reset.
    fn watch(
        self: &Arc<Self>,
        sb: &SandboxId,
        ctx: &RequestContext,
        id: &str,
        token: &str,
        key: &str,
    ) {
        let (state, sb, token) = (self.clone(), sb.clone(), token.to_string());
        let (account, region) = account_region(ctx);
        let record = format!("{account}/{region}/{id}");
        DbServers::of(&self.host).release_when(key.to_string(), move || {
            state
                .crud
                .get(&sb, BROKER, &record)
                .is_some_and(|r| r.body["_token"] == token.as_str())
        });
    }

    pub(crate) async fn create_broker(
        self: &Arc<Self>,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (id, broker, new) = self.new_broker(ctx, &input.body)?;
        let answer = json!({"brokerArn": broker["brokerArn"], "brokerId": id});
        if !new {
            return Ok(answer);
        }
        let started = self.start(ctx, &id, &broker).await;
        let _guard = self.lock();
        let Some(record) = self.record(ctx, BROKER, &id) else {
            return Ok(answer);
        };
        match started {
            Ok(local) => {
                let mut body = record.body.clone();
                body["brokerState"] = json!("RUNNING");
                if let Some(local) = local {
                    body["_local"] = local;
                }
                self.save(ctx, record, body)?;
                Ok(answer)
            }
            Err(e) => {
                self.drop_broker(ctx, &record);
                Err(CloudError::internal(format!(
                    "MCLE could not start the broker: {e}"
                )))
            }
        }
    }

    /// Removes a broker's record and the configuration made for it.
    fn drop_broker(&self, ctx: &RequestContext, record: &CrudRecord) {
        self.erase(ctx, record);
        for c in self.records(ctx, CONFIGURATION) {
            if c.body["_broker"] == record.body["brokerId"] {
                self.erase(ctx, &c);
            }
        }
    }

    pub(crate) fn describe_broker(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let body = self.broker(ctx, input)?.body;
        let mut out = shown(&body);
        out["brokerInstances"] = instances(&body);
        if body["engineType"] == ACTIVEMQ {
            let users: Vec<Value> = body["_users"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, u)| {
                    let mut user = json!({ "username": name });
                    if let Some(p) = u["_pending"].as_str() {
                        user["pendingChange"] = json!(p);
                    }
                    user
                })
                .collect();
            out["users"] = json!(users);
        }
        Ok(out)
    }

    pub(crate) fn list_brokers(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let all = self
            .records(ctx, BROKER)
            .iter()
            .map(|r| {
                let mut out = json!({});
                for k in [
                    "brokerArn",
                    "brokerId",
                    "brokerName",
                    "brokerState",
                    "created",
                    "deploymentMode",
                    "engineType",
                    "hostInstanceType",
                ] {
                    out[k] = r.body[k].clone();
                }
                out["engineType"] = shown(&r.body)["engineType"].clone();
                out
            })
            .collect();
        paged("brokerSummaries", all, input)
    }

    pub(crate) fn update_broker(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        if !b["ldapServerMetadata"].is_null()
            || !matches!(str_of(b, "authenticationStrategy"), "" | "SIMPLE")
        {
            return Err(bad("Only SIMPLE authentication is supported."));
        }
        if !matches!(str_of(b, "dataReplicationMode"), "" | "NONE")
            || !b["resourceShareArns"].is_null()
        {
            return Err(bad(
                "Data replication and resource shares are not supported.",
            ));
        }
        let _guard = self.lock();
        let record = self.broker(ctx, input)?;
        let mut body = record.body.clone();
        let engine = catalog::engine(str_of(&body, "engineType"))?;
        let mut out = json!({"brokerId": body["brokerId"]});
        if let Some(v) = b["engineVersion"].as_str() {
            let v = catalog::version(engine, Some(v))?;
            let position = |v: &str| catalog::versions(engine).iter().position(|x| *x == v);
            if position(v) < position(str_of(&body, "engineVersion")) {
                return Err(bad("The engine version cannot be downgraded."));
            }
            if v != str_of(&body, "engineVersion") {
                body["pendingEngineVersion"] = json!(v);
            }
            out["engineVersion"] = json!(v);
        }
        if let Some(class) = b["hostInstanceType"].as_str() {
            if !catalog::instance_types(engine).contains(&class) {
                return Err(bad(format!(
                    "hostInstanceType {class:?} is not supported for {engine}."
                )));
            }
            if class != str_of(&body, "hostInstanceType") {
                body["pendingHostInstanceType"] = json!(class);
            }
            out["hostInstanceType"] = json!(class);
        }
        if !b["securityGroups"].is_null() {
            body["pendingSecurityGroups"] = b["securityGroups"].clone();
            out["securityGroups"] = b["securityGroups"].clone();
        }
        if !b["logs"].is_null() {
            if b["logs"]["audit"] == true && engine == RABBITMQ {
                return Err(bad("Audit logs are only for ActiveMQ brokers."));
            }
            let mut pending = json!({});
            for k in ["general", "audit"] {
                if b["logs"][k].as_bool().is_some_and(|v| body["logs"][k] != v) {
                    pending[k] = b["logs"][k].clone();
                }
            }
            if pending.as_object().is_some_and(|o| !o.is_empty()) {
                body["logs"]["pending"] = pending;
            }
            out["logs"] = b["logs"].clone();
        }
        if !b["configuration"].is_null() {
            let c = self.configuration_id(ctx, &b["configuration"], engine)?;
            if c != body["configurations"]["current"] {
                body["configurations"]["pending"] = c.clone();
            }
            out["configuration"] = c;
        }
        for k in ["autoMinorVersionUpgrade", "maintenanceWindowStartTime"] {
            if !b[k].is_null() {
                body[k] = b[k].clone();
                out[k] = b[k].clone();
            }
        }
        self.save(ctx, record, body)?;
        Ok(out)
    }

    pub(crate) async fn reboot_broker(
        self: &Arc<Self>,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (id, broker) = {
            let _guard = self.lock();
            let record = self.broker(ctx, input)?;
            if record.body["brokerState"] != "RUNNING" {
                return Err(conflict("The broker is not running."));
            }
            let mut body = record.body.clone();
            apply_pending(&mut body);
            body["brokerState"] = json!("REBOOT_IN_PROGRESS");
            let id = str_of(&body, "brokerId").to_string();
            self.save(ctx, record, body.clone())?;
            (id, body)
        };
        let servers = DbServers::of(&self.host);
        let key = server_key(ctx, &id);
        // A broker loaded from a state snapshot has no container yet.
        let restarted = if servers.needs_password(&key, engine_of(&broker)) {
            self.start(ctx, &id, &broker).await
        } else if engine_of(&broker) == Engine::Activemq {
            servers
                .set_activemq_users(&key, &active_users(&broker))
                .await
                .map(|()| None)
        } else {
            servers
                .control(&key, mcle_engine_dbserver::Control::Restart)
                .await
                .map(|()| None)
        };
        let _guard = self.lock();
        if let Some(record) = self.record(ctx, BROKER, &id) {
            let mut body = record.body.clone();
            body["brokerState"] = json!("RUNNING");
            if let Ok(Some(local)) = &restarted {
                body["_local"] = local.clone();
            }
            self.save(ctx, record, body)?;
        }
        restarted
            .map_err(|e| CloudError::internal(format!("MCLE could not restart the broker: {e}")))?;
        Ok(json!({}))
    }

    pub(crate) async fn delete_broker(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let id = {
            let _guard = self.lock();
            let record = self.broker(ctx, input)?;
            let id = str_of(&record.body, "brokerId").to_string();
            self.drop_broker(ctx, &record);
            id
        };
        DbServers::of(&self.host)
            .release(&server_key(ctx, &id))
            .await;
        Ok(json!({ "brokerId": id }))
    }

    fn activemq(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let record = self.broker(ctx, input)?;
        if record.body["engineType"] != ACTIVEMQ {
            return Err(bad(
                "The user operations are only for ActiveMQ brokers; manage RabbitMQ users with \
                 its own management API.",
            ));
        }
        Ok(record)
    }

    /// Records a change of users, which a reboot applies.
    pub(crate) fn change_user(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let name = input.param("Username").unwrap_or_default().to_string();
        let b = &input.body;
        let _guard = self.lock();
        let record = self.activemq(ctx, input)?;
        let mut body = record.body.clone();
        let mut users = body["_users"].as_object().cloned().unwrap_or_default();
        let missing = || not_found(format!("User {name} does not exist."));
        match op {
            "CreateUser" => {
                if users.contains_key(&name) {
                    return Err(conflict(format!("User {name} already exists.")));
                }
                if users.len() >= MAX_USERS {
                    return Err(bad("A broker can have at most 250 users."));
                }
                let mut user = user_of(ACTIVEMQ, &name, b)?;
                user["_pending"] = json!("CREATE");
                users.insert(name, user);
            }
            "UpdateUser" => {
                let user = users.get(&name).ok_or_else(missing)?;
                if user["_pending"] == "DELETE" {
                    return Err(conflict(format!("User {name} is awaiting deletion.")));
                }
                let created = user["_pending"] == "CREATE";
                let mut next = match user.get("_next") {
                    Some(n) => n.clone(),
                    None => user.clone(),
                };
                next.as_object_mut().and_then(|o| o.remove("_pending"));
                for k in ["password", "groups", "consoleAccess"] {
                    if !b[k].is_null() {
                        next[k] = b[k].clone();
                    }
                }
                let mut next = user_of(ACTIVEMQ, &name, &next)?;
                let mut user = user.clone();
                if created {
                    next["_pending"] = json!("CREATE");
                    user = next;
                } else {
                    user["_pending"] = json!("UPDATE");
                    user["_next"] = next;
                }
                users.insert(name, user);
            }
            _ => {
                let user = users.get(&name).ok_or_else(missing)?;
                if user["_pending"] == "CREATE" {
                    users.remove(&name);
                } else {
                    let mut user = user.clone();
                    user["_pending"] = json!("DELETE");
                    user.as_object_mut().and_then(|o| o.remove("_next"));
                    users.insert(name, user);
                }
            }
        }
        body["_users"] = Value::Object(users);
        self.save(ctx, record, body)?;
        Ok(json!({}))
    }

    pub(crate) fn describe_user(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let name = input.param("Username").unwrap_or_default();
        let broker = self.activemq(ctx, input)?.body;
        let user = broker["_users"]
            .get(name)
            .ok_or_else(|| not_found(format!("User {name} does not exist.")))?;
        let mut out = json!({
            "brokerId": broker["brokerId"],
            "username": name,
            "consoleAccess": user["consoleAccess"],
            "groups": user["groups"],
            "replicationUser": false,
        });
        if let Some(change) = user["_pending"].as_str() {
            let next = user.get("_next").unwrap_or(user);
            out["pending"] = json!({
                "pendingChange": change,
                "consoleAccess": next["consoleAccess"],
                "groups": next["groups"],
            });
        }
        Ok(out)
    }

    pub(crate) fn list_users(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let broker = self.activemq(ctx, input)?.body;
        let all = broker["_users"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, u)| {
                let mut user = json!({ "username": name });
                if let Some(p) = u["_pending"].as_str() {
                    user["pendingChange"] = json!(p);
                }
                user
            })
            .collect();
        let mut out = paged("users", all, input)?;
        out["brokerId"] = broker["brokerId"].clone();
        out["maxResults"] = json!(input
            .query("maxResults")
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(100));
        Ok(out)
    }
}
