#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::shaper::{arm_id, arm_type, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_dbserver::{Control, DbServers, Engine, Spec};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const SERVER: &str = "server";
/// Which container belongs to a server record, kept apart so that no response shows it.
const BACKEND: &str = "mysql-server-backend";
const TYPE: &str = "Microsoft.DBforMySQL/flexibleServers";

/// Generic ARM CRUD for flexible servers and their databases, firewall rules and
/// configurations. Writes are asynchronous (202 + operation status), the admin password is
/// write-only, and start/stop move the server's state. With a data plane configured, a server
/// is a MySQL instance and its databases exist on it.
pub struct MySql {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(MySql {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

fn server_not_found(server: &str) -> CloudError {
    CloudError::not_found(format!(
        "The Resource '{TYPE}/{}' was not found.",
        server.rsplit('/').next().unwrap_or_default()
    ))
    .with_code("ResourceNotFound")
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameterValue")
}

fn check_firewall_rule(body: &Value) -> Result<(), CloudError> {
    let address = |k: &str| {
        body["properties"][k]
            .as_str()
            .and_then(|v| v.parse::<std::net::Ipv4Addr>().ok())
            .ok_or_else(|| invalid(format!("{k} must be an IPv4 address.")))
    };
    if address("startIpAddress")? > address("endIpAddress")? {
        return Err(invalid("startIpAddress must not be after endIpAddress."));
    }
    Ok(())
}

impl MySql {
    fn servers(&self) -> Arc<DbServers> {
        DbServers::of(&self.host)
    }

    fn server(&self, sb: &SandboxId, id: &str) -> Result<Value, CloudError> {
        self.generic
            .engine()
            .get(sb, SERVER, &id.to_ascii_lowercase())
            .map(|r| r.body)
            .ok_or_else(|| server_not_found(id))
    }

    /// The key of a server's container, if it has one.
    fn key(&self, sb: &SandboxId, id: &str) -> Option<String> {
        let record = self
            .generic
            .engine()
            .get(sb, BACKEND, &id.to_ascii_lowercase())?;
        record.body["key"].as_str().map(str::to_string)
    }

    fn set_state(&self, sb: &SandboxId, id: &str, state: &str) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let rec = engine
            .get(sb, SERVER, &id.to_ascii_lowercase())
            .ok_or_else(|| server_not_found(id))?;
        let mut body = rec.body.clone();
        body["properties"]["state"] = json!(state);
        engine.replace(sb, rec, body)?;
        Ok(())
    }

    async fn power(
        &self,
        sb: &SandboxId,
        id: &str,
        action: Control,
    ) -> Result<OpOutput, CloudError> {
        let state = self.server(sb, id)?["properties"]["state"].clone();
        let allowed = match action {
            Control::Start => state == "Stopped",
            Control::Stop | Control::Restart => state == "Ready",
        };
        if !allowed {
            return Err(CloudError::new(
                mcle_sdk::error::ErrorKind::Conflict,
                format!(
                    "The server is {} and cannot do this.",
                    state.as_str().unwrap_or("busy")
                ),
            )
            .with_code("ServerNotInExpectedState"));
        }
        if let Some(key) = self.key(sb, id) {
            self.servers()
                .control(&key, action)
                .await
                .map_err(CloudError::internal)?;
        }
        let state = match action {
            Control::Stop => "Stopped",
            _ => "Ready",
        };
        self.set_state(sb, id, state)?;
        Ok(OpOutput::empty(202))
    }

    /// Makes a new server's MySQL, or finds the one it already has.
    async fn provision(
        &self,
        sb: &SandboxId,
        id: &str,
        created: bool,
        sent: &Value,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let lower = id.to_ascii_lowercase();
        let name = id.rsplit('/').next().unwrap_or_default();
        let rec = engine
            .get(sb, SERVER, &lower)
            .ok_or_else(|| server_not_found(id))?;
        let mut body = rec.body.clone();
        let password = sent["properties"]["administratorLoginPassword"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if let Some(o) = body["properties"].as_object_mut() {
            o.remove("administratorLoginPassword");
        }
        let p = &mut body["properties"];
        if p["version"].is_null() {
            p["version"] = json!("8.0.21");
        }
        p["fullyQualifiedDomainName"] = json!(format!("{name}.mysql.database.azure.com"));
        let given = !password.is_empty();
        let spec = Spec::new(Engine::Mysql)
            .version(p["version"].as_str().unwrap_or("8.0"))
            .user(p["administratorLogin"].as_str().unwrap_or_default())
            .password(password)
            .standard_port();
        let stopped = p["state"] == "Stopped";
        let servers = self.servers();
        let known = self.key(sb, id);
        let key = known.clone().or_else(|| {
            ((created || given) && servers.active(Engine::Mysql)).then(|| {
                format!(
                    "{}/azure-mysql/{lower}/{}",
                    sb.0,
                    self.host.ids.alnum(8).to_ascii_lowercase()
                )
            })
        });
        // A server loaded from a state snapshot has no container until its password is set again.
        let starts = key
            .as_deref()
            .is_some_and(|k| servers.needs_password(k, Engine::Mysql));
        if let Some(key) = key.as_ref().filter(|_| given || !starts) {
            if let Some(ep) = servers
                .ensure(key, &spec)
                .await
                .map_err(CloudError::internal)?
            {
                p["fullyQualifiedDomainName"] = json!(ep.host);
            }
            if known.is_none() {
                let target = CrudTarget {
                    id: lower.clone(),
                    name: name.to_string(),
                    parent: String::new(),
                };
                engine.create(sb, BACKEND, &target, json!({ "key": key }))?;
            }
            if starts {
                let databases = format!("{lower}/databases/");
                for database in engine.list(sb, "database", "/") {
                    if database.id.to_ascii_lowercase().starts_with(&databases) {
                        servers
                            .create_database(key, &database.name)
                            .await
                            .map_err(CloudError::internal)?;
                    }
                }
                if stopped {
                    servers
                        .control(key, Control::Stop)
                        .await
                        .map_err(CloudError::internal)?;
                }
            }
            if known.is_none() || starts {
                self.watch(sb, &lower, key);
            }
        }
        Ok(engine.replace(sb, rec, body)?.body)
    }

    /// Stops the container when its server record goes away other than by a delete, as on reset.
    fn watch(&self, sb: &SandboxId, id: &str, key: &str) {
        let (crud, sb, id, owned) = (
            mcle_engine_crud::CrudEngine::new(&self.host),
            sb.clone(),
            id.to_string(),
            key.to_string(),
        );
        self.servers().release_when(key.to_string(), move || {
            crud.get(&sb, BACKEND, &id)
                .is_some_and(|r| r.body["key"] == owned.as_str())
        });
    }

    /// A server parameter that was never set reads as its system default.
    fn configuration(&self, sb: &SandboxId, id: &str) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        if let Some(rec) = engine.get(sb, "configuration", &id.to_ascii_lowercase()) {
            return Ok(rec.body);
        }
        self.server(sb, id.rsplitn(3, '/').nth(2).unwrap_or_default())?;
        Ok(
            json!({"id": id, "name": id.rsplit('/').next(), "type": arm_type(id),
            "properties": {"value": "", "defaultValue": "", "source": "system-default",
                "isConfigPendingRestart": "False", "isDynamicConfig": "True",
                "isReadOnly": "False"}}),
        )
    }

    fn name_availability(&self, sb: &SandboxId, name: &str) -> Value {
        let lower = !name.chars().any(|c| c.is_ascii_uppercase());
        let mut out = json!({"nameAvailable": true});
        let refused = if !(lower && global_names::valid_label(name, 3, 63, false)) {
            Some("The server name is not valid.")
        } else if !global_names::available(self.generic.engine(), sb, TYPE, name) {
            Some("Specified server name is already used.")
        } else {
            None
        };
        if let Some(message) = refused {
            out["nameAvailable"] = json!(false);
            out["message"] = json!(message);
        }
        out
    }
}

#[async_trait::async_trait]
impl ServiceFacade for MySql {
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
        let id = arm_id(&input.path);
        let parent = id.rsplit_once('/').map(|(s, _)| s).unwrap_or_default();
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        match meta.name {
            "Servers_Start" => return self.power(sb, parent, Control::Start).await,
            "Servers_Stop" => return self.power(sb, parent, Control::Stop).await,
            "Servers_Restart" => return self.power(sb, parent, Control::Restart).await,
            "Configurations_Get" => return Ok(OpOutput::json(self.configuration(sb, &id)?)),
            name if name.starts_with("CheckNameAvailability") => {
                let name = input.body["name"].as_str().unwrap_or_default();
                return Ok(OpOutput::json(self.name_availability(sb, name)));
            }
            _ => {}
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("mysql", meta.name))?;
        let writes = matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update);
        if writes && binding.resource == "firewall_rule" {
            check_firewall_rule(&input.body)?;
        }
        let existed = binding.resource == SERVER
            && engine.get(sb, SERVER, &id.to_ascii_lowercase()).is_some();
        let sent = input.body.clone();
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match (binding.resource, binding.verb) {
            (SERVER, CrudVerb::Upsert | CrudVerb::Update) => {
                match self.provision(sb, &id, !existed, &sent).await {
                    Ok(body) => {
                        if matches!(out.body, Body::Json(_)) {
                            out.body = Body::Json(body);
                        }
                    }
                    Err(e) => {
                        if !existed {
                            engine.delete(sb, SERVER, &id.to_ascii_lowercase());
                        }
                        return Err(e);
                    }
                }
            }
            (SERVER, CrudVerb::Delete) => {
                let key = self.key(sb, &id);
                engine.delete(sb, BACKEND, &id.to_ascii_lowercase());
                delete_descendants(engine, sb, &id);
                if let Some(key) = key {
                    self.servers().release(&key).await;
                }
            }
            ("database", CrudVerb::Upsert | CrudVerb::Delete) => {
                let server = id.rsplitn(3, '/').nth(2).unwrap_or_default();
                let name = id.rsplit('/').next().unwrap_or_default();
                if let Some(key) = self.key(sb, server) {
                    let servers = self.servers();
                    if binding.verb == CrudVerb::Upsert {
                        servers.create_database(&key, name).await
                    } else {
                        servers.drop_database(&key, name).await
                    }
                    .map_err(CloudError::internal)?;
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
