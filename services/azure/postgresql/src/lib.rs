#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::shaper::{arm_id, arm_type, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const SERVER: &str = "server";

fn server_key(ctx: &RequestContext, server: &str) -> String {
    format!(
        "{}/azure-postgresql/{}",
        ctx.sandbox.0,
        server.to_ascii_lowercase()
    )
}

/// Generic ARM CRUD for flexible servers and their databases, firewall rules,
/// configurations and administrators. Writes are asynchronous (202 + operation status),
/// the admin password is write-only, and start/stop move the server's state. With a data
/// plane configured, a server is a PostgreSQL instance and its databases exist on it.
pub struct PostgreSql {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(PostgreSql {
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
        "The Resource 'Microsoft.DBforPostgreSQL/flexibleServers/{}' was not found.",
        server.rsplit('/').next().unwrap_or_default()
    ))
    .with_code("ResourceNotFound")
}

fn is_guid(v: &str) -> bool {
    v.len() == 36
        && v.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn validate_administrator(id: &str, body: &Value) -> Result<(), CloudError> {
    let invalid = |m: String| CloudError::invalid(m).with_code("InvalidParameterValue");
    let object_id = id.rsplit('/').next().unwrap_or_default();
    if !is_guid(object_id) {
        return Err(invalid(format!(
            "The administrator object id '{object_id}' must be a GUID."
        )));
    }
    let p = &body["properties"];
    if !matches!(
        p["principalType"].as_str(),
        Some("User" | "Group" | "ServicePrincipal" | "Unknown")
    ) {
        return Err(invalid(
            "principalType must be one of User, Group, ServicePrincipal or Unknown.".into(),
        ));
    }
    if p["principalName"]
        .as_str()
        .is_none_or(|n| n.trim().is_empty())
    {
        return Err(invalid("principalName is required.".into()));
    }
    if p["tenantId"].as_str().is_none_or(|t| !is_guid(t)) {
        return Err(invalid("tenantId must be a GUID.".into()));
    }
    Ok(())
}

impl PostgreSql {
    fn set_state(&self, ctx: &RequestContext, server: &str, state: &str) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let rec = engine
            .get(&ctx.sandbox, SERVER, &server.to_ascii_lowercase())
            .ok_or_else(|| server_not_found(server))?;
        let mut body = rec.body.clone();
        body["properties"]["state"] = json!(state);
        engine.rewrite(&ctx.sandbox, rec, body)?;
        Ok(())
    }

    /// A server parameter that was never set reads as its system default.
    fn configuration(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if let Some(rec) = engine.get(sb, "configuration", &id.to_ascii_lowercase()) {
            return Ok(rec.body);
        }
        let server = id.rsplitn(3, '/').nth(2).unwrap_or_default();
        if engine
            .get(sb, SERVER, &server.to_ascii_lowercase())
            .is_none()
        {
            return Err(server_not_found(server));
        }
        Ok(
            json!({"id": id, "name": id.rsplit('/').next(), "type": arm_type(id),
            "properties": {"value": "", "defaultValue": "", "source": "system-default",
                "dataType": "String", "isConfigPendingRestart": false, "isDynamicConfig": true,
                "isReadOnly": false}}),
        )
    }
}

#[async_trait::async_trait]
impl ServiceFacade for PostgreSql {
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
        let server = id.rsplit_once('/').map(|(s, _)| s).unwrap_or_default();
        if meta.name.starts_with("NameAvailability_") {
            let name = input.body["name"].as_str().unwrap_or_default();
            let lower = !name.chars().any(|c| c.is_ascii_uppercase());
            let kind = "Microsoft.DBforPostgreSQL/flexibleServers";
            let mut out = json!({"name": name, "type": kind, "nameAvailable": true});
            let refused = if !(lower && global_names::valid_label(name, 3, 63, false)) {
                Some(("Invalid", "The server name is not valid."))
            } else if !global_names::available(self.generic.engine(), &ctx.sandbox, kind, name) {
                Some(("AlreadyExists", "Specified server name is already used."))
            } else {
                None
            };
            if let Some((reason, message)) = refused {
                out["nameAvailable"] = json!(false);
                out["reason"] = json!(reason);
                out["message"] = json!(message);
            }
            return Ok(OpOutput::json(out));
        }
        let state = match meta.name {
            "Configurations_Get" => return Ok(OpOutput::json(self.configuration(ctx, &id)?)),
            "Servers_Start" | "Servers_Restart" => Some("Ready"),
            "Servers_Stop" => Some("Stopped"),
            _ => None,
        };
        if let Some(state) = state {
            self.set_state(ctx, server, state)?;
            return Ok(OpOutput::empty(202));
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("postgresql", meta.name))?;
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if binding.resource == "administrator" {
            let from_item = if binding.verb == CrudVerb::List { 1 } else { 2 };
            let server = id.rsplitn(from_item + 1, '/').last().unwrap_or_default();
            if engine
                .get(sb, SERVER, &server.to_ascii_lowercase())
                .is_none()
            {
                return Err(server_not_found(server));
            }
            if binding.verb == CrudVerb::Upsert {
                validate_administrator(&id, &input.body)?;
            }
            if binding.verb == CrudVerb::Delete
                && engine
                    .get(sb, "administrator", &id.to_ascii_lowercase())
                    .is_none()
            {
                return Ok(OpOutput::empty(204));
            }
        }
        let mut input = input;
        // An on-demand backup is asked for with no body.
        if binding.resource == "backup" && input.body.is_null() {
            input.body = json!({});
        }
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match (binding.resource, binding.verb) {
            ("administrator", CrudVerb::Upsert) => {
                if let Some(rec) = engine.get(sb, "administrator", &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    body["properties"]["objectId"] =
                        json!(id.rsplit('/').next().unwrap_or_default());
                    let rec = engine.rewrite(sb, rec, body)?;
                    if matches!(out.body, Body::Json(_)) {
                        out.body = Body::Json(rec.body);
                    }
                }
            }
            (SERVER, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, SERVER, &id.to_ascii_lowercase()) {
                    let name = id.rsplit('/').next().unwrap_or_default();
                    let mut body = rec.body.clone();
                    let p = &mut body["properties"];
                    let spec = Spec::new(Engine::Postgres)
                        .version(p["version"].as_str().unwrap_or("16"))
                        .user(p["administratorLogin"].as_str().unwrap_or_default())
                        .password(p["administratorLoginPassword"].as_str().unwrap_or_default())
                        .standard_port();
                    if let Some(o) = p.as_object_mut() {
                        o.remove("administratorLoginPassword");
                    }
                    p["fullyQualifiedDomainName"] =
                        json!(format!("{name}.postgres.database.azure.com"));
                    let servers = DbServers::of(&self.host);
                    let key = server_key(ctx, &id);
                    // A server loaded from a state snapshot has no container until its
                    // password is set again.
                    let starts = servers.needs_password(&key, Engine::Postgres);
                    if !starts || !spec.password.is_empty() {
                        if let Some(ep) = servers
                            .ensure(&key, &spec)
                            .await
                            .map_err(CloudError::internal)?
                        {
                            p["fullyQualifiedDomainName"] = json!(ep.host);
                        }
                        if starts {
                            let databases = format!("{}/databases/", id.to_ascii_lowercase());
                            for database in engine.list(sb, "database", "/") {
                                if database.id.to_ascii_lowercase().starts_with(&databases) {
                                    servers
                                        .create_database(&key, &database.name)
                                        .await
                                        .map_err(CloudError::internal)?;
                                }
                            }
                        }
                    }
                    let rec = engine.rewrite(sb, rec, body)?;
                    if matches!(out.body, Body::Json(_)) {
                        out.body = Body::Json(rec.body);
                    }
                }
            }
            (SERVER, CrudVerb::Delete) => {
                delete_descendants(engine, sb, &id);
                DbServers::of(&self.host)
                    .release(&server_key(ctx, &id))
                    .await;
            }
            ("database", CrudVerb::Upsert) => {
                let server = id.rsplitn(3, '/').nth(2).unwrap_or_default();
                let name = id.rsplit('/').next().unwrap_or_default();
                DbServers::of(&self.host)
                    .create_database(&server_key(ctx, server), name)
                    .await
                    .map_err(CloudError::internal)?;
            }
            _ => {}
        }
        Ok(out)
    }
}
