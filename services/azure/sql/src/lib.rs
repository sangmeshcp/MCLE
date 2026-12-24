#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants, seed_child};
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

/// The policies every database has from the moment it exists.
fn policies(location: &Value) -> [(&'static str, &'static str, Value); 5] {
    [
        (
            "long_term_retention_policy",
            "backupLongTermRetentionPolicies/default",
            json!({"properties": {"weeklyRetention": "PT0S", "monthlyRetention": "PT0S",
                "yearlyRetention": "PT0S", "weekOfYear": 0}}),
        ),
        (
            "short_term_retention_policy",
            "backupShortTermRetentionPolicies/default",
            json!({"properties": {"retentionDays": 7, "diffBackupIntervalInHours": 12}}),
        ),
        (
            "geo_backup_policy",
            "geoBackupPolicies/Default",
            json!({"location": location, "kind": null,
                "properties": {"state": "Enabled", "storageType": "Premium"}}),
        ),
        (
            "security_alert_policy",
            "securityAlertPolicies/Default",
            json!({"properties": {"state": "Disabled", "disabledAlerts": [""],
                "emailAddresses": [""], "emailAccountAdmins": false, "retentionDays": 0,
                "storageEndpoint": "", "creationTime": "0001-01-01T00:00:00Z"}}),
        ),
        (
            "transparent_data_encryption",
            "transparentDataEncryption/Current",
            json!({"properties": {"state": "Enabled"}}),
        ),
    ]
}

impl Sql {
    fn set_status(
        &self,
        ctx: &RequestContext,
        db: &str,
        status: &str,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let rec = engine
            .get(&ctx.sandbox, DB, &db.to_ascii_lowercase())
            .ok_or_else(|| {
                CloudError::not_found(format!(
                    "The requested resource of type 'Microsoft.Sql/servers/databases' with name '{}' was not found.",
                    db.rsplit('/').next().unwrap_or_default()
                ))
                .with_code("ResourceNotFound")
            })?;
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
        input: OpInput,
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
                out.body = Body::Json(rec.body);
                if previous.is_none() {
                    for (ty, suffix, policy) in policies(&location) {
                        seed_child(engine, sb, ty, &id, suffix, policy)?;
                    }
                }
            }
            (DB, CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}
