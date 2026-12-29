//! Instance and database administration: MCLE's own records, with each database's schema
//! mirrored onto the emulator.

use crate::backups::BACKUP;
use crate::{invalid, Spanner};
use mcle_cloud_gcp::emulator::{self, exists, update_mask};
use mcle_cloud_gcp::lists;
use mcle_cloud_gcp::{iam, ts};
use mcle_engine_dbserver::Endpoint;
use mcle_engine_upstream::status_error;
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};
use std::time::Duration;

const INSTANCE: &str = "spanner_instance";
pub(crate) const DATABASE: &str = "spanner_database";
/// Each database's DDL statements, in order.
pub(crate) const DDL: &str = "spanner_ddl";
const OPERATION: &str = "spanner_operation";
/// The name each instance has on the emulator.
const ENGINE: &str = "spanner_engine";

const INSTANCE_ADMIN: &str = "google.spanner.admin.instance.v1.InstanceAdmin";
const DATABASE_ADMIN: &str = "google.spanner.admin.database.v1.DatabaseAdmin";
const INSTANCE_TYPES: &str = "type.googleapis.com/google.spanner.admin.instance.v1";
pub(crate) const DATABASE_TYPES: &str = "type.googleapis.com/google.spanner.admin.database.v1";
const CONFIGS: [&str; 3] = [
    "emulator-config",
    "regional-us-central1",
    "regional-europe-west1",
];
/// Statements kept for one database.
const MAX_STATEMENTS: usize = 10_000;

/// `[a-z][a-z0-9-]*[a-z0-9]` of a length in `range`; databases also take `_`.
pub(crate) fn valid_id(id: &str, range: std::ops::RangeInclusive<usize>, underscore: bool) -> bool {
    range.contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || underscore && c == b'_'
        })
}

fn failed_precondition(message: String) -> CloudError {
    invalid(message).with_code("FAILED_PRECONDITION")
}

fn display_name(sent: &Value) -> Result<(), CloudError> {
    match sent.as_str() {
        Some(name) if !(4..=30).contains(&name.chars().count()) => {
            Err(invalid("display_name must be between 4 and 30 characters."))
        }
        _ => Ok(()),
    }
}

/// Below 1000 processing units come in hundreds, above in thousands.
fn processing_units(units: i64) -> Result<(), CloudError> {
    let step = if units < 1000 { 100 } else { 1000 };
    if units % step != 0 {
        return Err(invalid(format!(
            "processing_units must be a multiple of {step}."
        )));
    }
    Ok(())
}

/// Without an engine DDL is not parsed; only what is plainly no schema statement is refused.
fn check_statements(statements: &[String]) -> Result<(), CloudError> {
    const VERBS: [&str; 7] = [
        "CREATE", "ALTER", "DROP", "GRANT", "REVOKE", "ANALYZE", "RENAME",
    ];
    let bad = statements.iter().find(|s| {
        !s.split_whitespace()
            .next()
            .is_some_and(|w| VERBS.iter().any(|v| w.eq_ignore_ascii_case(v)))
    });
    match bad {
        Some(s) => Err(invalid(format!(
            "Error parsing Spanner DDL statement: {s:?} is not a schema statement."
        ))),
        None => Ok(()),
    }
}

/// The database a `CREATE DATABASE` statement names.
fn database_id(statement: &str) -> Option<&str> {
    let mut words = statement.split_whitespace();
    let create = words.next()?.eq_ignore_ascii_case("create");
    let database = words.next()?.eq_ignore_ascii_case("database");
    let id = words.next()?;
    (create && database && words.next().is_none())
        .then(|| id.trim_matches(|c| c == '`' || c == '"'))
}

pub(crate) fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

/// The operation, unless it finished with an error.
fn succeeded(op: Value) -> Result<Value, CloudError> {
    match op["error"]["code"].as_i64() {
        Some(code) if code != 0 => {
            let message = op["error"]["message"].as_str().unwrap_or_default();
            Err(status_error(code, message))
        }
        _ => Ok(op),
    }
}

pub(crate) fn instance_of(database: &str) -> &str {
    database.rsplit_once("/databases/").map_or("", |(i, _)| i)
}

impl Spanner {
    pub(crate) fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    /// A finished long-running operation on `resource`, kept so that it can be read again.
    pub(crate) fn operation(
        &self,
        ctx: &RequestContext,
        resource: &str,
        response: (String, Value),
        metadata: (String, Value),
        id: Option<&str>,
    ) -> Result<OpOutput, CloudError> {
        let id = id.map_or_else(
            || format!("_auto_{}", self.host.ids.hex(16)),
            str::to_string,
        );
        let name = format!("{resource}/operations/{id}");
        let typed = |(kind, mut v): (String, Value)| {
            v["@type"] = json!(kind);
            v
        };
        let body = json!({
            "name": name,
            "done": true,
            "metadata": typed(metadata),
            "response": typed(response),
        });
        let sb = &ctx.sandbox;
        self.records
            .insert(sb, OPERATION, "Operation", resource, &name, body)
            .map(OpOutput::json)
    }

    /// Calls an admin method that starts an operation, and waits for it to finish.
    async fn run(
        &self,
        endpoint: &Endpoint,
        method: &str,
        request: Value,
    ) -> Result<Value, CloudError> {
        let server = (endpoint.host.as_str(), endpoint.port);
        let grpc = self.grpc()?;
        let mut op = grpc.unary(server, method, request).await?;
        for _ in 0..3000 {
            if op["done"] == json!(true) {
                break;
            }
            mcle_engine_upstream::sleep(Duration::from_millis(10)).await;
            let name = json!({"name": op["name"]});
            op = grpc
                .unary(server, "google.longrunning.Operations/GetOperation", name)
                .await?;
        }
        if op["done"] != json!(true) {
            return Err(CloudError::internal(
                "the emulator did not finish the operation",
            ));
        }
        Ok(op)
    }

    /// The name `instance` has on the emulator.
    fn engine_instance(&self, sb: &SandboxId, instance: &str) -> Result<String, CloudError> {
        let record = self.records.get(sb, ENGINE, "Instance", instance)?;
        let id = record.body["id"].as_str().unwrap_or_default();
        let project = instance.split('/').nth(1).unwrap_or_default();
        Ok(format!("projects/{project}/instances/{id}"))
    }

    async fn ensure_instance(
        &self,
        ctx: &RequestContext,
        endpoint: &Endpoint,
        instance: &str,
    ) -> Result<String, CloudError> {
        let engine = self.engine_instance(&ctx.sandbox, instance)?;
        let key = (ctx.sandbox.clone(), instance.to_string());
        if self.tracked().instances.get(&key) == Some(&engine) {
            return Ok(engine);
        }
        let (parent, id) = engine.split_once("/instances/").unwrap_or_default();
        let request = json!({
            "parent": parent,
            "instanceId": id,
            "instance": {
                "config": format!("{parent}/instanceConfigs/emulator-config"),
                "displayName": "mcle",
                "nodeCount": 1,
            },
        });
        match self
            .run(
                endpoint,
                &format!("{INSTANCE_ADMIN}/CreateInstance"),
                request,
            )
            .await
            .and_then(succeeded)
        {
            Ok(_) => {}
            Err(e) if e.code == "ALREADY_EXISTS" => {}
            Err(e) => return Err(e),
        }
        self.tracked().instances.insert(key, engine.clone());
        Ok(engine)
    }

    /// The request that creates a database on the emulator.
    fn create_request(parent: &str, id: &str, dialect: &str, statements: &[String]) -> Value {
        let postgres = dialect == "POSTGRESQL";
        let quote = if postgres { '"' } else { '`' };
        let mut request = json!({
            "parent": parent,
            "createStatement": format!("CREATE DATABASE {quote}{id}{quote}"),
        });
        if postgres {
            request["databaseDialect"] = json!(dialect);
        } else if !statements.is_empty() {
            request["extraStatements"] = json!(statements);
        }
        request
    }

    /// Creates the database on the emulator, with its schema, unless this process already has,
    /// and answers its name there.
    pub(crate) async fn ensure_database(
        &self,
        ctx: &RequestContext,
        endpoint: &Endpoint,
        record: &CrudRecord,
    ) -> Result<String, CloudError> {
        let name = &record.id;
        let id = name.rsplit('/').next().unwrap_or_default();
        let parent = self
            .ensure_instance(ctx, endpoint, instance_of(name))
            .await?;
        let engine = format!("{parent}/databases/{id}");
        let key = (ctx.sandbox.clone(), name.clone());
        if self.tracked().databases.get(&key) == Some(&engine) {
            return Ok(engine);
        }
        let statements = self
            .records
            .0
            .get(&ctx.sandbox, DDL, name)
            .map(|r| strings(&r.body["statements"]))
            .unwrap_or_default();
        let dialect = record.body["databaseDialect"].as_str().unwrap_or_default();
        let request = Self::create_request(&parent, id, dialect, &statements);
        match self
            .run(
                endpoint,
                &format!("{DATABASE_ADMIN}/CreateDatabase"),
                request,
            )
            .await
            .and_then(succeeded)
        {
            Ok(_) => {
                if dialect == "POSTGRESQL" && !statements.is_empty() {
                    let request = json!({"database": engine, "statements": statements});
                    let method = format!("{DATABASE_ADMIN}/UpdateDatabaseDdl");
                    succeeded(self.run(endpoint, &method, request).await?)?;
                }
            }
            Err(e) if e.code == "ALREADY_EXISTS" => {}
            Err(e) => return Err(e),
        }
        self.tracked().databases.insert(key, engine.clone());
        Ok(engine)
    }

    pub(crate) fn forget(&self, sb: &SandboxId, database: &str) {
        let key = (sb.clone(), database.to_string());
        let mut tracked = self.tracked();
        tracked.databases.remove(&key);
        tracked
            .instances
            .remove(&(sb.clone(), instance_of(database).to_string()));
    }

    /// Drops from the emulator what was deleted here, or by a reset or an expired sandbox.
    pub(crate) async fn sweep(&self) {
        let gone = |sb: &SandboxId, instance: &str, engine: &str| {
            self.engine_instance(sb, instance)
                .map_or(true, |now| !engine.starts_with(&now))
        };
        let (instances, databases): (Vec<_>, Vec<_>) = {
            let held: Vec<_> = {
                let tracked = self.tracked();
                tracked
                    .instances
                    .iter()
                    .map(|(k, v)| (false, k.clone(), v.clone()))
                    .chain(
                        tracked
                            .databases
                            .iter()
                            .map(|(k, v)| (true, k.clone(), v.clone())),
                    )
                    .collect()
            };
            held.into_iter()
                .filter(|(database, (sb, name), engine)| match database {
                    true => {
                        self.records.0.get(sb, DATABASE, name).is_none()
                            || gone(sb, instance_of(name), engine)
                    }
                    false => gone(sb, name, engine),
                })
                .partition(|(database, ..)| !database)
        };
        if instances.is_empty() && databases.is_empty() {
            return;
        }
        let Ok(endpoint) = self.endpoint().await else {
            return;
        };
        let server = (endpoint.host.as_str(), endpoint.port);
        for (database, key, engine) in databases.into_iter().chain(instances) {
            let (method, request) = match database {
                true => (
                    format!("{DATABASE_ADMIN}/DropDatabase"),
                    json!({ "database": engine }),
                ),
                false => (
                    format!("{INSTANCE_ADMIN}/DeleteInstance"),
                    json!({ "name": engine }),
                ),
            };
            let result = match self.grpc() {
                Ok(grpc) => grpc.unary(server, &method, request).await,
                Err(e) => Err(e),
            };
            match result {
                Err(e) if e.code != "NOT_FOUND" => {
                    tracing::warn!("dropping {engine} from the emulator: {}", e.message);
                }
                _ => {
                    let mut tracked = self.tracked();
                    match database {
                        true => tracked.databases.remove(&key),
                        false => tracked.instances.remove(&key),
                    };
                }
            }
        }
    }

    pub(crate) async fn admin(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let param = |name: &str| input.param(name).unwrap_or_default();
        let project = format!("projects/{}", param("projectsId"));
        let instance = format!("{project}/instances/{}", param("instancesId"));
        let database = format!("{instance}/databases/{}", param("databasesId"));
        let body = &input.body;

        if op.ends_with("IamPolicy") || op.ends_with(".testIamPermissions") {
            let resource = iam::resource_name(input);
            if op.contains(".backups.") {
                self.backup(sb, &resource)?;
            } else {
                let (kind, what) = match op.contains(".databases.") {
                    true => (DATABASE, "Database"),
                    false => (INSTANCE, "Instance"),
                };
                self.records.get(sb, kind, what, &resource)?;
            }
            return iam::serve_policy_op(&self.host, ctx, op, &resource, input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("spanner", op)));
        }

        let config = |id: &str| {
            json!({
                "name": format!("{project}/instanceConfigs/{id}"),
                "displayName": id,
                "replicas": [{"location": "us-central1", "type": "READ_WRITE", "defaultLeaderLocation": true}],
            })
        };
        if let Some((_, verb)) = op.split_once(".instances.operations.") {
            return self.operations_op(ctx, verb, &instance, input);
        }
        if let Some((_, verb)) = op.split_once(".databases.operations.") {
            return self.operations_op(ctx, verb, &database, input);
        }
        if let Some((_, verb)) = op.split_once(".backups.operations.") {
            let backup = format!("{instance}/backups/{}", param("backupsId"));
            return self.operations_op(ctx, verb, &backup, input);
        }
        if let Some((_, verb)) = op.split_once(".instances.backups.") {
            return self.backup_op(ctx, verb, &instance, input);
        }
        Ok(match op {
            "projects.instanceConfigs.list" => OpOutput::json(lists::page(
                input,
                "instanceConfigs",
                CONFIGS.iter().map(|c| config(c)).collect(),
            )?),
            "projects.instanceConfigs.get" => {
                let id = param("instanceConfigsId");
                if !CONFIGS.contains(&id) {
                    return Err(emulator::not_found("Instance config", id));
                }
                OpOutput::json(config(id))
            }
            "projects.instances.create" => {
                let id = body["instanceId"].as_str().unwrap_or_default();
                if !valid_id(id, 2..=64, false) {
                    return Err(invalid(format!("Invalid instance_id {id:?}.")));
                }
                let name = format!("{project}/instances/{id}");
                let sent = &body["instance"];
                let used = sent["config"].as_str().unwrap_or_default();
                if !CONFIGS
                    .iter()
                    .any(|c| used == format!("{project}/instanceConfigs/{c}"))
                {
                    return Err(emulator::not_found("Instance config", used));
                }
                display_name(&sent["displayName"])?;
                let nodes = sent["nodeCount"].as_i64().unwrap_or_default();
                let units = sent["processingUnits"].as_i64().unwrap_or_default();
                if nodes < 0 || units < 0 || nodes > 1_000_000 || units > 1_000_000_000 {
                    return Err(invalid("Invalid instance capacity."));
                }
                if nodes > 0 && units > 0 {
                    return Err(invalid("Set only one of node_count and processing_units."));
                }
                if units > 0 {
                    processing_units(units)?;
                }
                if sent.get("autoscalingConfig").is_some() {
                    return Err(CloudError::new(
                        mcle_sdk::error::ErrorKind::NotImplemented,
                        "MCLE: autoscaling is not implemented.",
                    ));
                }
                let units = match (nodes, units) {
                    (0, 0) => 1000,
                    (0, u) => u,
                    (n, _) => n * 1000,
                };
                let record = json!({
                    "name": name,
                    "config": used,
                    "displayName": sent["displayName"].as_str().unwrap_or(id),
                    "nodeCount": units / 1000,
                    "processingUnits": units,
                    "state": "READY",
                    "labels": sent["labels"].as_object().cloned().unwrap_or_default(),
                    "createTime": self.now(),
                });
                let records = &self.records;
                let record = records.insert(sb, INSTANCE, "Instance", &project, &name, record)?;
                let engine = json!({ "id": emulator::engine_id(&self.host) });
                records.insert(sb, ENGINE, "Instance", &project, &name, engine)?;
                self.operation(
                    ctx,
                    &name,
                    (format!("{INSTANCE_TYPES}.Instance"), record),
                    (
                        format!("{INSTANCE_TYPES}.CreateInstanceMetadata"),
                        json!({"startTime": self.now(), "endTime": self.now()}),
                    ),
                    None,
                )?
            }
            "projects.instances.get" => {
                OpOutput::json(self.records.get(sb, INSTANCE, "Instance", &instance)?.body)
            }
            "projects.instances.list" => {
                let all: Vec<Value> = self
                    .records
                    .children(sb, INSTANCE, &project)
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                OpOutput::json(lists::page(input, "instances", all)?)
            }
            "projects.instances.patch" => {
                let rec = self.records.get(sb, INSTANCE, "Instance", &instance)?;
                let sent = &body["instance"];
                let fields = update_mask(input);
                if fields.is_empty() {
                    return Err(invalid("field_mask must name a field"));
                }
                let mut updated = rec.body.clone();
                for f in fields {
                    match f.as_str() {
                        "displayName" => {
                            display_name(&sent[&f])?;
                            updated[&f] = sent[&f].clone();
                        }
                        "labels" => {
                            updated[&f] = json!(sent[&f].as_object().cloned().unwrap_or_default());
                        }
                        "nodeCount" | "processingUnits" => {
                            let n = sent[&f].as_i64().unwrap_or_default();
                            if n == 0 {
                                continue;
                            }
                            if !(1..=1_000_000).contains(&n) {
                                return Err(invalid("Invalid instance capacity."));
                            }
                            let units = if f == "nodeCount" { n * 1000 } else { n };
                            processing_units(units)?;
                            updated["processingUnits"] = json!(units);
                            updated["nodeCount"] = json!(units / 1000);
                        }
                        // Clients name every field they hold, changed or not.
                        "config" if sent[&f] == rec.body[&f] => {}
                        other => return Err(invalid(format!("cannot update {other:?}"))),
                    }
                }
                let record = self.records.0.rewrite(sb, rec, updated)?.body;
                self.operation(
                    ctx,
                    &instance,
                    (format!("{INSTANCE_TYPES}.Instance"), record),
                    (
                        format!("{INSTANCE_TYPES}.UpdateInstanceMetadata"),
                        json!({"startTime": self.now(), "endTime": self.now()}),
                    ),
                    None,
                )?
            }
            "projects.instances.delete" => {
                self.records.get(sb, INSTANCE, "Instance", &instance)?;
                if !self.backups_of(sb, &instance).is_empty() {
                    return Err(failed_precondition(format!(
                        "Cannot delete instance {instance} while it has backups."
                    )));
                }
                let protected = |r: &CrudRecord| r.body["enableDropProtection"] == true;
                if self
                    .records
                    .children(sb, DATABASE, &instance)
                    .iter()
                    .any(protected)
                {
                    return Err(failed_precondition(format!(
                        "Cannot delete instance {instance}: a database has drop protection."
                    )));
                }
                for d in self.records.children(sb, BACKUP, &instance) {
                    self.records.0.delete(sb, BACKUP, &d.id);
                }
                for d in self.records.children(sb, DATABASE, &instance) {
                    self.records.0.delete(sb, DATABASE, &d.id);
                    self.records.0.delete(sb, DDL, &d.id);
                }
                self.records.0.delete(sb, ENGINE, &instance);
                self.records.0.delete(sb, INSTANCE, &instance);
                self.sweep().await;
                OpOutput::json(json!({}))
            }
            "projects.instances.databases.create" => {
                self.create_database(ctx, &instance, body).await?
            }
            "projects.instances.databases.get" => {
                OpOutput::json(self.records.get(sb, DATABASE, "Database", &database)?.body)
            }
            "projects.instances.databases.list" => {
                self.records.get(sb, INSTANCE, "Instance", &instance)?;
                let all: Vec<Value> = self
                    .records
                    .children(sb, DATABASE, &instance)
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                OpOutput::json(lists::page(input, "databases", all)?)
            }
            "projects.instances.databases.getDdl" => {
                let record = self.records.get(sb, DATABASE, "Database", &database)?;
                if self.active() {
                    let endpoint = self.endpoint().await?;
                    let engine = self.ensure_database(ctx, &endpoint, &record).await?;
                    let server = (endpoint.host.as_str(), endpoint.port);
                    let method = format!("{DATABASE_ADMIN}/GetDatabaseDdl");
                    let request = json!({ "database": engine });
                    OpOutput::json(self.grpc()?.unary(server, &method, request).await?)
                } else {
                    let ddl = self.records.get(sb, DDL, "Database", &database)?;
                    OpOutput::json(json!({"statements": ddl.body["statements"]}))
                }
            }
            "projects.instances.databases.patch" => {
                let record = self.records.get(sb, DATABASE, "Database", &database)?;
                if update_mask(input) != ["enableDropProtection"] {
                    return Err(invalid(
                        "Only enable_drop_protection can be updated: update_mask must name it.",
                    ));
                }
                let mut updated = record.body.clone();
                let sent = body.get("database").unwrap_or(body);
                updated["enableDropProtection"] =
                    json!(sent["enableDropProtection"].as_bool().unwrap_or(false));
                let record = self.records.0.rewrite(sb, record, updated)?.body;
                self.operation(
                    ctx,
                    &database,
                    (format!("{DATABASE_TYPES}.Database"), record),
                    (
                        format!("{DATABASE_TYPES}.UpdateDatabaseMetadata"),
                        json!({"request": {"database": {"name": database}}}),
                    ),
                    None,
                )?
            }
            "projects.instances.databases.restore" => self.restore(ctx, &instance, body).await?,
            "projects.instances.databaseOperations.list" => {
                self.instance(sb, &instance)?;
                self.list_operations(sb, &format!("{instance}/databases/"), input)?
            }
            "projects.instances.backupOperations.list" => {
                self.instance(sb, &instance)?;
                self.list_operations(sb, &format!("{instance}/backups/"), input)?
            }
            "projects.instances.databases.updateDdl" => {
                self.update_ddl(ctx, &database, body).await?
            }
            "projects.instances.databases.dropDatabase" => {
                let record = self.records.get(sb, DATABASE, "Database", &database)?;
                if record.body["enableDropProtection"] == true {
                    return Err(failed_precondition(format!(
                        "Database {database} has drop protection enabled."
                    )));
                }
                self.records.0.delete(sb, DATABASE, &database);
                self.records.0.delete(sb, DDL, &database);
                self.sweep().await;
                OpOutput::json(json!({}))
            }
            _ => return Err(CloudError::not_implemented("spanner", op)),
        })
    }

    pub(crate) fn instance(&self, sb: &SandboxId, name: &str) -> Result<Value, CloudError> {
        Ok(self.records.get(sb, INSTANCE, "Instance", name)?.body)
    }

    fn list_operations(
        &self,
        sb: &SandboxId,
        prefix: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let all: Vec<Value> = self
            .records
            .0
            .list(sb, OPERATION, prefix)
            .into_iter()
            .map(|r| r.body)
            .collect();
        lists::page(input, "operations", all).map(OpOutput::json)
    }

    /// The operations of one resource. They are finished when made, so cancelling changes nothing.
    fn operations_op(
        &self,
        ctx: &RequestContext,
        verb: &str,
        resource: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        if verb == "list" {
            let all: Vec<Value> = self
                .records
                .children(sb, OPERATION, resource)
                .into_iter()
                .map(|r| r.body)
                .collect();
            return lists::page(input, "operations", all).map(OpOutput::json);
        }
        let name = format!(
            "{resource}/operations/{}",
            input.param("operationsId").unwrap_or_default()
        );
        let record = self.records.get(sb, OPERATION, "Operation", &name)?;
        Ok(OpOutput::json(match verb {
            "get" => record.body,
            "cancel" => json!({}),
            "delete" => {
                self.records.0.delete(sb, OPERATION, &name);
                json!({})
            }
            _ => return Err(CloudError::not_implemented("spanner", &ctx.op)),
        }))
    }

    async fn create_database(
        &self,
        ctx: &RequestContext,
        instance: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        self.records.get(sb, INSTANCE, "Instance", instance)?;
        let statement = body["createStatement"].as_str().unwrap_or_default();
        let id = database_id(statement)
            .filter(|id| valid_id(id, 2..=30, true))
            .ok_or_else(|| invalid(format!("Invalid create_statement {statement:?}.")))?;
        let name = format!("{instance}/databases/{id}");
        if self.records.0.get(sb, DATABASE, &name).is_some() {
            return Err(exists("Database", &name));
        }
        let dialect = match body["databaseDialect"].as_str() {
            Some("POSTGRESQL") => "POSTGRESQL",
            _ => "GOOGLE_STANDARD_SQL",
        };
        let statements = strings(&body["extraStatements"]);
        check_statements(&statements)?;
        if statements.len() > MAX_STATEMENTS {
            return Err(invalid("Too many statements."));
        }
        if dialect == "POSTGRESQL" && !statements.is_empty() {
            return Err(invalid(
                "PostgreSQL databases take no extra_statements; use UpdateDatabaseDdl.",
            ));
        }
        if self.active() {
            let endpoint = self.endpoint().await?;
            let parent = self.ensure_instance(ctx, &endpoint, instance).await?;
            let request = Self::create_request(&parent, id, dialect, &statements);
            let method = format!("{DATABASE_ADMIN}/CreateDatabase");
            let failed = |mut e: CloudError| {
                e.message = e.message.replace(&parent, instance);
                e
            };
            self.run(&endpoint, &method, request)
                .await
                .and_then(succeeded)
                .map_err(failed)?;
            let engine = format!("{parent}/databases/{id}");
            let key = (sb.clone(), name.clone());
            self.tracked().databases.insert(key, engine);
        }
        let record = json!({
            "name": name,
            "state": "READY",
            "createTime": self.now(),
            "databaseDialect": dialect,
            "versionRetentionPeriod": "1h",
        });
        let records = &self.records;
        let record = records.insert(sb, DATABASE, "Database", instance, &name, record)?;
        let ddl = json!({ "statements": statements });
        records.insert(sb, DDL, "Database", instance, &name, ddl)?;
        self.operation(
            ctx,
            &name,
            (format!("{DATABASE_TYPES}.Database"), record),
            (
                format!("{DATABASE_TYPES}.CreateDatabaseMetadata"),
                json!({ "database": name }),
            ),
            None,
        )
    }

    async fn update_ddl(
        &self,
        ctx: &RequestContext,
        database: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let record = self.records.get(sb, DATABASE, "Database", database)?;
        let ddl = self.records.get(sb, DDL, "Database", database)?;
        let added = strings(&body["statements"]);
        check_statements(&added)?;
        let operation_id = body["operationId"].as_str().filter(|i| !i.is_empty());
        if let Some(id) = operation_id {
            if !valid_id(id, 1..=128, true) {
                return Err(invalid(format!("Invalid operation_id {id:?}.")));
            }
            let name = format!("{database}/operations/{id}");
            if self.records.0.get(sb, OPERATION, &name).is_some() {
                return Err(exists("Operation", &name));
            }
        }
        let mut statements = strings(&ddl.body["statements"]);
        if added.is_empty() || statements.len() + added.len() > MAX_STATEMENTS {
            return Err(invalid(
                "statements must hold a reasonable number of statements.",
            ));
        }
        let mut applied = added.len();
        let mut failure = None;
        if self.active() {
            let endpoint = self.endpoint().await?;
            let engine = self.ensure_database(ctx, &endpoint, &record).await?;
            let request = json!({"database": engine, "statements": added});
            let method = format!("{DATABASE_ADMIN}/UpdateDatabaseDdl");
            let op = self
                .run(&endpoint, &method, request)
                .await
                .map_err(|mut e| {
                    e.message = e.message.replace(&engine, database);
                    e
                })?;
            if let Some(code) = op["error"]["code"].as_i64() {
                // The statements before the failing one stay applied.
                applied = op["metadata"]["commitTimestamps"]
                    .as_array()
                    .map_or(0, Vec::len)
                    .min(added.len());
                let message = op["error"]["message"].as_str().unwrap_or_default();
                failure = Some(status_error(code, &message.replace(&engine, database)));
            }
        }
        // Appended to what is stored now: others may have added theirs meanwhile.
        self.records
            .0
            .update::<CloudError>(sb, DDL, &ddl.id, |ddl| {
                let mut statements = strings(&ddl.body["statements"]);
                statements.extend(added.iter().take(applied).cloned());
                Ok(json!({ "statements": statements }))
            })?;
        if let Some(e) = failure {
            return Err(e);
        }
        let times = vec![self.now(); applied];
        let empty = "type.googleapis.com/google.protobuf.Empty".to_string();
        self.operation(
            ctx,
            database,
            (empty, json!({ "value": {} })),
            (
                format!("{DATABASE_TYPES}.UpdateDatabaseDdlMetadata"),
                json!({"database": database, "statements": added, "commitTimestamps": times}),
            ),
            operation_id,
        )
    }
}
