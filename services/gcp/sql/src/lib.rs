#![forbid(unsafe_code)]

mod backups;
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::{digits, ts};
use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const INSTANCE: &str = "sql_instance";
const DATABASE: &str = "sql_database";
const USER: &str = "sql_user";
const OPERATION: &str = "sql_operation";
const BASE: &str = "https://sqladmin.googleapis.com/sql/v1beta4/";

/// Cloud SQL instances, databases and users. Every mutation answers with a finished
/// `sql#operation` that stays readable through `operations.get`.
pub struct Sql {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Sql {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn error(kind: ErrorKind, reason: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(reason)
}

fn merge(dst: &mut Value, src: &Value, deep: bool) {
    let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) else {
        return;
    };
    for (k, v) in s {
        match d.get_mut(k) {
            Some(cur) if deep && cur.is_object() && v.is_object() => merge(cur, v, false),
            _ => {
                d.insert(k.clone(), v.clone());
            }
        }
    }
}

fn settings_defaults(version: &str) -> Value {
    let pg = version.starts_with("POSTGRES");
    json!({
        "kind": "sql#settings",
        "settingsVersion": "1",
        "tier": "db-f1-micro",
        "availabilityType": "ZONAL",
        "pricingPlan": "PER_USE",
        "activationPolicy": "ALWAYS",
        "replicationType": "SYNCHRONOUS",
        "dataDiskType": "PD_SSD",
        "dataDiskSizeGb": "10",
        "storageAutoResize": true,
        "storageAutoResizeLimit": "0",
        "edition": "ENTERPRISE",
        "connectorEnforcement": "NOT_REQUIRED",
        "deletionProtectionEnabled": false,
        "ipConfiguration": {"ipv4Enabled": true, "sslMode": "ALLOW_UNENCRYPTED_AND_ENCRYPTED"},
        "backupConfiguration": {
            "kind": "sql#backupConfiguration",
            "enabled": false,
            "startTime": "00:00",
            "binaryLogEnabled": !pg,
            "pointInTimeRecoveryEnabled": false,
            "transactionLogRetentionDays": 7,
            "backupRetentionSettings": {"retentionUnit": "COUNT", "retainedBackups": 7},
        },
        "locationPreference": {"kind": "sql#locationPreference"},
    })
}

impl Sql {
    fn project(input: &OpInput) -> String {
        input.param("project").unwrap_or_default().to_string()
    }

    fn instance_key(input: &OpInput) -> String {
        format!(
            "projects/{}/instances/{}",
            Self::project(input),
            input.param("instance").unwrap_or_default()
        )
    }

    fn instance(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, INSTANCE, &Self::instance_key(input))
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "instanceDoesNotExist",
                    "The Cloud SQL instance does not exist.",
                )
            })
    }

    fn operation(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        ty: &str,
        target: &str,
    ) -> Result<Value, CloudError> {
        let project = Self::project(input);
        let hex = self.host.ids.pick_alphabet(32, b"0123456789abcdef");
        let name = format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        );
        let now = ts(self.host.clock.now());
        let body = json!({
            "kind": "sql#operation",
            "name": name,
            "status": "DONE",
            "operationType": ty,
            "user": "mcle@mcle-project.iam.gserviceaccount.com",
            "insertTime": now,
            "startTime": now,
            "endTime": now,
            "targetId": target,
            "targetProject": project,
            "targetLink": format!("{BASE}projects/{project}/instances/{target}"),
            "selfLink": format!("{BASE}projects/{project}/operations/{name}"),
        });
        let t = CrudTarget {
            id: format!("projects/{project}/operations/{name}"),
            name: name.clone(),
            parent: format!("projects/{project}/operations/"),
        };
        self.engine
            .create(&ctx.sandbox, OPERATION, &t, body.clone())?;
        Ok(body)
    }

    fn children(&self, ctx: &RequestContext, ty: &str, parent: &str) -> Vec<CrudRecord> {
        let mut v: Vec<_> = self
            .engine
            .list(&ctx.sandbox, ty, parent)
            .into_iter()
            .filter(|r| r.parent == parent)
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn insert_instance(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let project = Self::project(input);
        let name = input.body["name"].as_str().unwrap_or_default().to_string();
        if name.is_empty() {
            return Err(error(
                ErrorKind::InvalidArgument,
                "required",
                "Missing parameter: name",
            ));
        }
        let version = input.body["databaseVersion"]
            .as_str()
            .unwrap_or("MYSQL_8_0")
            .to_string();
        let region = input.body["region"]
            .as_str()
            .unwrap_or("us-central1")
            .to_string();
        let mut settings = settings_defaults(&version);
        merge(&mut settings, &input.body["settings"], true);
        let zone = settings["locationPreference"]["zone"]
            .as_str()
            .map_or_else(|| format!("{region}-a"), str::to_string);
        let mut body = input.body.clone();
        let Some(o) = body.as_object_mut() else {
            return Err(error(ErrorKind::InvalidArgument, "invalid", "Invalid body"));
        };
        o.remove("rootPassword");
        let octet = digits(&self.host, 2);
        let ip = format!("34.31.{}.{}", &octet[..1], &octet[1..]);
        let defaults: Map<String, Value> = serde_json::from_value(json!({
            "kind": "sql#instance",
            "state": "RUNNABLE",
            "databaseVersion": version,
            "region": region,
            "gceZone": zone,
            "backendType": "SECOND_GEN",
            "instanceType": "CLOUD_SQL_INSTANCE",
            "project": project,
            "connectionName": format!("{project}:{region}:{name}"),
            "databaseInstalledVersion": version,
            "maintenanceVersion": format!("{version}.R20261101.01_00"),
            "createTime": ts(self.host.clock.now()),
            "ipAddresses": [{"type": "PRIMARY", "ipAddress": ip}],
            "serviceAccountEmailAddress": format!("p{}-abcdef@gcp-sa-cloud-sql.iam.gserviceaccount.com", digits(&self.host, 12)),
            "serverCaCert": {
                "kind": "sql#sslCert",
                "certSerialNumber": "0",
                "cert": "-----BEGIN CERTIFICATE-----\nMCLE\n-----END CERTIFICATE-----",
                "commonName": "C=US,O=Google\\, Inc,CN=Google Cloud SQL Server CA",
                "sha1Fingerprint": digits(&self.host, 40),
                "instance": name,
                "createTime": ts(self.host.clock.now()),
                "expirationTime": "2036-12-01T00:00:00Z",
            },
            "selfLink": format!("{BASE}projects/{project}/instances/{name}"),
            "settings": settings,
        }))
        .unwrap_or_default();
        for (k, v) in defaults {
            if k == "settings" || !o.contains_key(&k) {
                o.insert(k, v);
            }
        }
        let t = CrudTarget {
            id: format!("projects/{project}/instances/{name}"),
            name: name.clone(),
            parent: format!("projects/{project}/instances/"),
        };
        self.engine
            .create(&ctx.sandbox, INSTANCE, &t, body)?
            .ok_or_else(|| {
                error(
                    ErrorKind::Conflict,
                    "instanceAlreadyExists",
                    "The Cloud SQL instance already exists.",
                )
            })?;
        self.operation(ctx, input, "CREATE", &name)
    }

    fn mutate_instance(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        replace: bool,
    ) -> Result<Value, CloudError> {
        let rec = self.instance(ctx, input)?;
        let mut body = rec.body.clone();
        let version = body["settings"]["settingsVersion"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1);
        let mut patch = input.body.clone();
        if let Some(o) = patch.as_object_mut() {
            for k in [
                "name",
                "project",
                "selfLink",
                "connectionName",
                "kind",
                "rootPassword",
            ] {
                o.remove(k);
            }
        }
        if replace {
            let mut settings = settings_defaults(body["databaseVersion"].as_str().unwrap_or(""));
            merge(&mut settings, &patch["settings"], true);
            body["settings"] = settings;
            if let Some(o) = patch.as_object_mut() {
                o.remove("settings");
            }
        }
        merge(&mut body, &patch, true);
        body["settings"]["settingsVersion"] = json!((version + 1).to_string());
        let name = rec.name.clone();
        self.engine.replace(&ctx.sandbox, rec, body)?;
        self.operation(ctx, input, "UPDATE", &name)
    }

    fn db_key(input: &OpInput, name: &str) -> String {
        format!("{}/databases/{name}", Self::instance_key(input))
    }

    fn database(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let name = input.param("database").unwrap_or_default();
        self.engine
            .get(&ctx.sandbox, DATABASE, &Self::db_key(input, name))
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "notFound",
                    format!("Database '{name}' does not exist."),
                )
            })
    }

    fn user_key(input: &OpInput, name: &str, host: &str) -> String {
        format!("{}/users/{name}@{host}", Self::instance_key(input))
    }

    fn user_target(input: &OpInput) -> (String, String) {
        let name = input
            .param("name")
            .or_else(|| input.query("name"))
            .or_else(|| input.body["name"].as_str())
            .unwrap_or_default()
            .to_string();
        let host = input
            .query("host")
            .or_else(|| input.body["host"].as_str())
            .unwrap_or_default()
            .to_string();
        (name, host)
    }

    fn user(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let (name, host) = Self::user_target(input);
        self.engine
            .get(&ctx.sandbox, USER, &Self::user_key(input, &name, &host))
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "notFound",
                    format!("User '{name}' does not exist."),
                )
            })
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let project = Self::project(input);
        let op = op.strip_prefix("sql.").unwrap_or(op);
        Ok(match op {
            "instances.insert" => self.insert_instance(ctx, input)?,
            "instances.get" => self.instance(ctx, input)?.body,
            "instances.list" => {
                let items: Vec<Value> = self
                    .children(ctx, INSTANCE, &format!("projects/{project}/instances/"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"kind": "sql#instancesList", "items": items})
            }
            "instances.patch" => self.mutate_instance(ctx, input, false)?,
            "instances.update" => self.mutate_instance(ctx, input, true)?,
            "instances.restart" => {
                let rec = self.instance(ctx, input)?;
                self.operation(ctx, input, "RESTART", &rec.name)?
            }
            "instances.delete" => {
                let rec = self.instance(ctx, input)?;
                if rec.body["settings"]["deletionProtectionEnabled"] == true {
                    return Err(error(
                        ErrorKind::InvalidArgument,
                        "deletionProtectionEnabled",
                        "The instance is protected. Please disable the deletion protection and try again.",
                    ));
                }
                let key = rec.id.clone();
                // Backup runs go with their instance; the project's backups stay.
                for ty in [DATABASE, USER, "sql_backup_run"] {
                    for child in self.engine.list(sb, ty, &format!("{key}/")) {
                        self.engine.delete(sb, ty, &child.id);
                    }
                }
                self.engine.delete(sb, INSTANCE, &key);
                self.operation(ctx, input, "DELETE", &rec.name)?
            }
            "databases.insert" => {
                let inst = self.instance(ctx, input)?;
                let name = input.body["name"].as_str().unwrap_or_default().to_string();
                let pg = inst.body["databaseVersion"]
                    .as_str()
                    .is_some_and(|v| v.starts_with("POSTGRES"));
                let mut body = json!({
                    "kind": "sql#database",
                    "charset": if pg { "UTF8" } else { "utf8mb3" },
                    "collation": if pg { "en_US.UTF8" } else { "utf8mb3_general_ci" },
                });
                merge(&mut body, &input.body, false);
                body["project"] = json!(project);
                body["instance"] = json!(inst.name);
                body["selfLink"] = json!(format!("{BASE}{}/databases/{name}", inst.id));
                let t = CrudTarget {
                    id: Self::db_key(input, &name),
                    name: name.clone(),
                    parent: format!("{}/databases/", inst.id),
                };
                self.engine.create(sb, DATABASE, &t, body)?.ok_or_else(|| {
                    error(
                        ErrorKind::Conflict,
                        "alreadyExists",
                        format!("Database '{name}' already exists."),
                    )
                })?;
                self.operation(ctx, input, "CREATE_DATABASE", &inst.name)?
            }
            "databases.get" => self.database(ctx, input)?.body,
            "databases.list" => {
                let inst = self.instance(ctx, input)?;
                let items: Vec<Value> = self
                    .children(ctx, DATABASE, &format!("{}/databases/", inst.id))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"kind": "sql#databasesList", "items": items})
            }
            "databases.patch" | "databases.update" => {
                let rec = self.database(ctx, input)?;
                let mut body = rec.body.clone();
                let mut patch = input.body.clone();
                if let Some(o) = patch.as_object_mut() {
                    for k in ["name", "instance", "project", "selfLink", "kind"] {
                        o.remove(k);
                    }
                }
                merge(&mut body, &patch, false);
                self.engine.replace(sb, rec, body)?;
                let inst = input.param("instance").unwrap_or_default().to_string();
                self.operation(ctx, input, "UPDATE_DATABASE", &inst)?
            }
            "databases.delete" => {
                let rec = self.database(ctx, input)?;
                self.engine.delete(sb, DATABASE, &rec.id);
                let inst = input.param("instance").unwrap_or_default().to_string();
                self.operation(ctx, input, "DELETE_DATABASE", &inst)?
            }
            "users.insert" => {
                let inst = self.instance(ctx, input)?;
                let (name, host) = Self::user_target(input);
                let mut body = input.body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("password");
                }
                body["kind"] = json!("sql#user");
                body["project"] = json!(project);
                body["instance"] = json!(inst.name);
                if body["type"].is_null() {
                    body["type"] = json!("BUILT_IN");
                }
                let t = CrudTarget {
                    id: Self::user_key(input, &name, &host),
                    name: format!("{name}@{host}"),
                    parent: format!("{}/users/", inst.id),
                };
                self.engine.create(sb, USER, &t, body)?.ok_or_else(|| {
                    error(
                        ErrorKind::Conflict,
                        "alreadyExists",
                        format!("User '{name}' already exists."),
                    )
                })?;
                self.operation(ctx, input, "CREATE_USER", &inst.name)?
            }
            "users.get" => self.user(ctx, input)?.body,
            "users.list" => {
                let inst = self.instance(ctx, input)?;
                let items: Vec<Value> = self
                    .children(ctx, USER, &format!("{}/users/", inst.id))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"kind": "sql#usersList", "items": items})
            }
            "users.update" => {
                let rec = self.user(ctx, input)?;
                let mut body = rec.body.clone();
                let mut patch = input.body.clone();
                if let Some(o) = patch.as_object_mut() {
                    for k in ["name", "host", "instance", "project", "kind", "password"] {
                        o.remove(k);
                    }
                }
                merge(&mut body, &patch, false);
                self.engine.replace(sb, rec, body)?;
                let inst = input.param("instance").unwrap_or_default().to_string();
                self.operation(ctx, input, "UPDATE_USER", &inst)?
            }
            "users.delete" => {
                let rec = self.user(ctx, input)?;
                self.engine.delete(sb, USER, &rec.id);
                let inst = input.param("instance").unwrap_or_default().to_string();
                self.operation(ctx, input, "DELETE_USER", &inst)?
            }
            "operations.get" => {
                let name = input.param("operation").unwrap_or_default();
                self.engine
                    .get(
                        sb,
                        OPERATION,
                        &format!("projects/{project}/operations/{name}"),
                    )
                    .ok_or_else(|| {
                        error(
                            ErrorKind::NotFound,
                            "operationDoesNotExist",
                            format!("The Cloud SQL operation '{name}' does not exist."),
                        )
                    })?
                    .body
            }
            "operations.list" => {
                let items: Vec<Value> = self
                    .children(ctx, OPERATION, &format!("projects/{project}/operations/"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"kind": "sql#operationsList", "items": items})
            }
            "tiers.list" => {
                let items: Vec<Value> = [
                    ("db-f1-micro", 644_245_094u64),
                    ("db-g1-small", 1_825_361_100),
                    ("db-custom-1-3840", 4_026_531_840),
                    ("db-custom-2-7680", 8_053_063_680),
                ]
                .iter()
                .map(|(t, ram)| json!({"kind": "sql#tier", "tier": t, "RAM": ram.to_string(), "DiskQuota": "3000957190144", "region": ["us-central1"]}))
                .collect();
                json!({"kind": "sql#tiersList", "items": items})
            }
            _ => return self.backup_op(ctx, op, input),
        })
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
        let op = meta.name.strip_prefix("sql.").unwrap_or(meta.name);
        let instance = input
            .param("instance")
            .map(str::to_string)
            .unwrap_or_else(|| input.body["name"].as_str().unwrap_or_default().to_string());
        let key = format!(
            "{}/gcp-sql/projects/{}/instances/{instance}",
            ctx.sandbox.0,
            Self::project(&input)
        );
        let servers = DbServers::of(&self.host);
        let out = {
            // One change at a time: a handler reads records, changes them and writes them back.
            static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _turn = TURN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.handle(ctx, meta.name, &input)?
        };
        match op {
            "instances.insert" => {
                let version = input.body["databaseVersion"]
                    .as_str()
                    .unwrap_or("MYSQL_8_0");
                let (engine, user) = if version.starts_with("POSTGRES") {
                    (Engine::Postgres, "postgres")
                } else if version.starts_with("SQLSERVER") {
                    (Engine::SqlServer, "sqlserver")
                } else {
                    (Engine::Mysql, "root")
                };
                let spec = Spec::new(engine)
                    .version(version)
                    .user(user)
                    .password(input.body["rootPassword"].as_str().unwrap_or_default())
                    .standard_port();
                let started = servers.ensure(&key, &spec).await;
                let id = format!("projects/{}/instances/{instance}", Self::project(&input));
                match started {
                    Ok(Some(ep)) => {
                        if let Some(rec) = self.engine.get(&ctx.sandbox, INSTANCE, &id) {
                            let mut body = rec.body.clone();
                            body["ipAddresses"][0]["ipAddress"] = json!(ep.host);
                            self.engine.rewrite(&ctx.sandbox, rec, body)?;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.engine.delete(&ctx.sandbox, INSTANCE, &id);
                        return Err(CloudError::internal(e));
                    }
                }
            }
            "instances.delete" => servers.release(&key).await,
            "databases.insert" => servers
                .create_database(&key, input.body["name"].as_str().unwrap_or_default())
                .await
                .map_err(CloudError::internal)?,
            "users.insert" | "users.update" => {
                if let Some(pw) = input.body["password"].as_str() {
                    let (name, _) = Self::user_target(&input);
                    servers
                        .create_user(&key, &name, pw)
                        .await
                        .map_err(CloudError::internal)?;
                }
            }
            _ => {}
        }
        Ok(OpOutput::json(out))
    }
}
