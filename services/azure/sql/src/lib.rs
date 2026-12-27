#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod policies;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants, merge, seed_child};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const DB: &str = "database";
const SERVER: &str = "server";

fn server_key(ctx: &RequestContext, server: &str) -> String {
    format!(
        "{}/azure-sql/{}",
        ctx.sandbox.0,
        server.to_ascii_lowercase()
    )
}

/// Generic ARM CRUD for SQL servers and databases. A new database comes online with its
/// backup, security alert and encryption policies in place, and reports its service objective.
/// With a data plane configured, a server is a SQL Server instance and its databases exist on it.
pub struct Sql {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Sql {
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

/// The id of the server a database id is under.
fn server_of(db: &str) -> String {
    db.rsplitn(3, '/')
        .nth(2)
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Copies, restores, replicas and elastic pools need data MCLE does not keep.
fn unsupported_database_options(body: &Value) -> Result<(), CloudError> {
    let p = &body["properties"];
    let mode = p["createMode"].as_str().unwrap_or("Default");
    let option = if !mode.eq_ignore_ascii_case("Default") {
        "createMode"
    } else if p["elasticPoolId"].as_str().is_some_and(|id| !id.is_empty()) {
        "elasticPoolId"
    } else {
        return Ok(());
    };
    Err(CloudError::invalid(format!(
        "MCLE does not support the database property '{option}'."
    ))
    .with_code("InvalidParameterValue"))
}

fn rename(object: &mut Value, from: &str, to: &str) {
    if let Some(o) = object.as_object_mut() {
        if let Some(v) = o.remove(from) {
            o.insert(to.into(), v);
        }
    }
}

fn missing(kind: &str, id: &str) -> CloudError {
    CloudError::not_found(format!(
        "The requested resource of type 'Microsoft.Sql/{kind}' with name '{}' was not found.",
        id.rsplit('/').next().unwrap_or_default()
    ))
    .with_code("ResourceNotFound")
}

impl Sql {
    /// `body` with the restore window its short-term retention policy gives it now.
    fn view_database(&self, ctx: &RequestContext, mut body: Value) -> Value {
        let engine = self.generic.engine();
        let id = body["id"].as_str().unwrap_or_default().to_ascii_lowercase();
        let days = engine
            .get(
                &ctx.sandbox,
                policies::SHORT_TERM,
                &format!("{id}/backupshorttermretentionpolicies/default"),
            )
            .and_then(|r| r.body["properties"]["retentionDays"].as_u64());
        if let (Some(days), Some(rec)) = (days, engine.get(&ctx.sandbox, DB, &id)) {
            body["properties"]["earliestRestoreDate"] = json!(policies::earliest_restore(
                rec.created,
                self.host.clock.now(),
                days
            ));
        }
        body
    }

    /// Check a policy write against its database and fill in the properties it leaves out.
    fn check_policy(
        &self,
        ctx: &RequestContext,
        resource: &str,
        id: &str,
        input: &mut OpInput,
    ) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        // `<database>/<collection>/<name>`
        let db = id.rsplitn(3, '/').nth(2).unwrap_or_default();
        let database = engine
            .get(sb, DB, &db.to_ascii_lowercase())
            .ok_or_else(|| missing("servers/databases", db).with_code("ParentResourceNotFound"))?;
        let name = id.rsplit('/').next().unwrap_or_default();
        let (_, suffix, default) = policies::defaults(&database.body["location"])
            .into_iter()
            .find(|(ty, ..)| *ty == resource)
            .ok_or_else(|| CloudError::internal("unknown policy"))?;
        if !suffix
            .rsplit('/')
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
        {
            return Err(CloudError::invalid(format!(
                "Invalid value '{name}' for the policy name."
            ))
            .with_code("InvalidParameterValue"));
        }
        let mut properties = default["properties"].clone();
        if input.method.eq_ignore_ascii_case("PATCH") {
            if let Some(old) = engine.get(sb, resource, &id.to_ascii_lowercase()) {
                merge(&mut properties, &old.body["properties"]);
            }
        }
        if input.body["properties"].is_object() {
            merge(&mut properties, &input.body["properties"]);
        }
        let sku = database.body["sku"]["name"].as_str().unwrap_or_default();
        policies::validate(resource, &properties, sku)?;
        if !input.body.is_object() {
            input.body = json!({});
        }
        input.body["properties"] = properties;
        if !default["location"].is_null() {
            input.body["location"] = default["location"].clone();
        }
        Ok(())
    }

    fn set_status(
        &self,
        ctx: &RequestContext,
        db: &str,
        status: &str,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let rec = engine
            .get(&ctx.sandbox, DB, &db.to_ascii_lowercase())
            .ok_or_else(|| missing("servers/databases", db))?;
        let sku = rec.body["sku"]["name"].as_str().unwrap_or_default();
        if !sku.to_ascii_uppercase().starts_with("DW") {
            return Err(CloudError::invalid(
                "Pause and resume are only supported for data warehouse databases.",
            )
            .with_code("UnsupportedDatabaseOperation"));
        }
        let mut body = rec.body.clone();
        body["properties"]["status"] = json!(status);
        Ok(engine.replace(&ctx.sandbox, rec, body)?.body)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Sql {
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
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        let db = id.rsplit_once('/').map(|(d, _)| d).unwrap_or_default();
        if meta.name == "Servers_CheckNameAvailability" {
            let name = input.body["name"].as_str().unwrap_or_default();
            let lower = !name.chars().any(|c| c.is_ascii_uppercase());
            let mut out = json!({"name": name, "available": true});
            if !(lower && global_names::valid_label(name, 1, 63, false)) {
                out["available"] = json!(false);
                out["reason"] = json!("Invalid");
                out["message"] = json!(format!("'{name}' is not a valid server name."));
            } else if !global_names::available(
                self.generic.engine(),
                &ctx.sandbox,
                "Microsoft.Sql/servers",
                name,
            ) {
                out["available"] = json!(false);
                out["reason"] = json!("AlreadyExists");
                out["message"] = json!(format!("The server name '{name}' is already in use."));
            }
            return Ok(OpOutput::json(out));
        }
        match meta.name {
            "Databases_Pause" => return Ok(OpOutput::json(self.set_status(ctx, db, "Paused")?)),
            "Databases_Resume" => return Ok(OpOutput::json(self.set_status(ctx, db, "Online")?)),
            _ => {}
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("sql", meta.name))?;
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = engine.get(sb, DB, &id.to_ascii_lowercase());
        if binding.resource == DB && matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update) {
            unsupported_database_options(&input.body)?;
            if engine.get(sb, SERVER, &server_of(&id)).is_none() {
                return Err(CloudError::not_found(format!(
                    "The requested resource of type 'Microsoft.Sql/servers' with name '{}' was not found.",
                    server_of(&id).rsplit('/').next().unwrap_or_default()
                ))
                .with_code("ResourceNotFound"));
            }
        }
        // The 2014 API spells the encryption state `status`.
        let old_tde = binding.resource == policies::TDE
            && input
                .query("api-version")
                .is_some_and(|v| v.starts_with("2014"));
        if old_tde {
            rename(&mut input.body["properties"], "status", "state");
        }
        if policies::is_policy(binding.resource)
            && matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update)
        {
            self.check_policy(ctx, binding.resource, &id, &mut input)?;
        }
        let mut out = self.generic.serve(ctx, meta, input).await?;
        match (binding.resource, binding.verb) {
            (SERVER, CrudVerb::Upsert | CrudVerb::Update) => {
                let Some(rec) = engine.get(sb, SERVER, &id.to_ascii_lowercase()) else {
                    return Ok(out);
                };
                let name = id.rsplit('/').next().unwrap_or_default();
                let mut body = rec.body.clone();
                let p = &mut body["properties"];
                let spec = Spec::new(Engine::SqlServer)
                    .version(p["version"].as_str().unwrap_or("12.0"))
                    .user(p["administratorLogin"].as_str().unwrap_or_default())
                    .password(p["administratorLoginPassword"].as_str().unwrap_or_default())
                    .standard_port();
                if let Some(o) = p.as_object_mut() {
                    o.remove("administratorLoginPassword");
                }
                p["fullyQualifiedDomainName"] = json!(format!("{name}.database.windows.net"));
                if let Some(ep) = DbServers::of(&self.host)
                    .ensure(&server_key(ctx, &id), &spec)
                    .await
                    .map_err(CloudError::internal)?
                {
                    p["fullyQualifiedDomainName"] = json!(ep.host);
                }
                let rec = engine.replace(sb, rec, body)?;
                if matches!(out.body, Body::Json(_)) {
                    out.body = Body::Json(rec.body);
                }
            }
            (SERVER, CrudVerb::Delete) => {
                delete_descendants(engine, sb, &id);
                DbServers::of(&self.host)
                    .release(&server_key(ctx, &id))
                    .await;
            }
            (DB, CrudVerb::Upsert | CrudVerb::Update) => {
                let Some(rec) = engine.get(sb, DB, &id.to_ascii_lowercase()) else {
                    return Ok(out);
                };
                let mut body = rec.body.clone();
                let sku = body["sku"].clone();
                let created = previous.as_ref().map(|p| p.created).unwrap_or(rec.created);
                let fmt = |t: time::OffsetDateTime| {
                    t.format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default()
                };
                let p = &mut body["properties"];
                if let Some(known) = previous
                    .as_ref()
                    .map(|r| &r.body["properties"]["databaseId"])
                {
                    p["databaseId"] = known.clone();
                }
                if p["databaseId"].is_null() {
                    p["databaseId"] = json!(self.host.ids.uuid().to_string());
                }
                p["creationDate"] = json!(fmt(created));
                p["earliestRestoreDate"] = json!(fmt(created));
                if let Some(name) = sku["name"].as_str() {
                    p["currentServiceObjectiveName"] = json!(name);
                    p["requestedServiceObjectiveName"] = json!(name);
                    p["currentSku"] = sku.clone();
                }
                let location = body["location"].clone();
                let server = id.rsplitn(3, '/').nth(2).unwrap_or_default();
                let name = id.rsplit('/').next().unwrap_or_default();
                if previous.is_none() && !name.eq_ignore_ascii_case("master") {
                    DbServers::of(&self.host)
                        .create_database(&server_key(ctx, server), name)
                        .await
                        .map_err(CloudError::internal)?;
                }
                let rec = engine.replace(sb, rec, body)?;
                if previous.is_none() {
                    for (ty, suffix, policy) in policies::defaults(&location) {
                        seed_child(engine, sb, ty, &id, suffix, policy)?;
                    }
                }
                out.body = Body::Json(self.view_database(ctx, rec.body));
            }
            (DB, CrudVerb::Read) => {
                if let Body::Json(body) = &mut out.body {
                    *body = self.view_database(ctx, body.take());
                }
            }
            (DB, CrudVerb::List) => {
                if let Body::Json(list) = &mut out.body {
                    for item in list["value"].as_array_mut().into_iter().flatten() {
                        *item = self.view_database(ctx, item.take());
                    }
                }
            }
            (DB, CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        if old_tde {
            if let Body::Json(body) = &mut out.body {
                if let Some(list) = body["value"].as_array_mut() {
                    for item in list {
                        rename(&mut item["properties"], "state", "status");
                    }
                } else {
                    rename(&mut body["properties"], "state", "status");
                }
            }
        }
        Ok(out)
    }
}
