//! Backup runs, the project-level backups API, restores and clones. A backup keeps the names
//! of an instance's databases and users, not their data.

use crate::{error, Sql, DATABASE, INSTANCE, USER};
use mcle_cloud_gcp::{digits, ts};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const RUN: &str = "sql_backup_run";
const BACKUP: &str = "sql_backup";

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "invalid", msg)
}

fn missing(what: &str) -> CloudError {
    error(
        ErrorKind::NotFound,
        "notFound",
        format!("{what} does not exist."),
    )
}

/// The record without the contents it keeps for restores.
fn shown(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.remove("contents");
    }
    body
}

impl Sql {
    fn instance_at(
        &self,
        ctx: &RequestContext,
        project: &str,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(
                &ctx.sandbox,
                INSTANCE,
                &format!("projects/{project}/instances/{name}"),
            )
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "instanceDoesNotExist",
                    "The Cloud SQL instance does not exist.",
                )
            })
    }

    /// The database and user records of an instance.
    fn contents(&self, ctx: &RequestContext, instance: &str) -> Value {
        let of = |ty: &str, part: &str| -> Vec<Value> {
            self.children(ctx, ty, &format!("{instance}/{part}/"))
                .into_iter()
                .map(|r| json!({"name": r.name, "body": r.body}))
                .collect()
        };
        json!({"databases": of(DATABASE, "databases"), "users": of(USER, "users")})
    }

    /// Replaces the databases and users of `instance` with `contents`.
    fn put_contents(
        &self,
        ctx: &RequestContext,
        instance: &CrudRecord,
        contents: &Value,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let project = instance.id.split('/').nth(1).unwrap_or_default();
        for (ty, part) in [(DATABASE, "databases"), (USER, "users")] {
            for old in self.children(ctx, ty, &format!("{}/{part}/", instance.id)) {
                self.engine.delete(sb, ty, &old.id);
            }
            for item in contents[part].as_array().into_iter().flatten() {
                let name = item["name"].as_str().unwrap_or_default();
                let mut body = item["body"].clone();
                body["instance"] = json!(instance.name);
                body["project"] = json!(project);
                let target = CrudTarget {
                    id: format!("{}/{part}/{name}", instance.id),
                    name: name.to_string(),
                    parent: format!("{}/{part}/", instance.id),
                };
                self.engine.create(sb, ty, &target, body)?;
            }
        }
        Ok(())
    }

    fn run(
        &self,
        ctx: &RequestContext,
        project: &str,
        instance: &str,
        id: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(
                &ctx.sandbox,
                RUN,
                &format!("projects/{project}/instances/{instance}/backupRuns/{id}"),
            )
            .ok_or_else(|| missing("The backup run"))
    }

    pub(crate) fn backup_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let project = input
            .param("project")
            .or_else(|| input.param("projectsId"))
            .unwrap_or_default()
            .to_string();
        let now = ts(self.host.clock.now());
        // Operations are recorded under `input`'s `project`.
        let mut scoped = input.clone();
        scoped
            .path_params
            .push(("project".to_string(), project.clone()));
        Ok(match op {
            "backupRuns.insert" => {
                let instance = self.instance(ctx, input)?;
                let id = digits(&self.host, 13);
                let key = format!("{}/backupRuns/{id}", instance.id);
                let body = json!({
                    "kind": "sql#backupRun",
                    "id": id,
                    "instance": instance.name,
                    "description": input.body["description"].as_str().unwrap_or_default(),
                    "type": "ON_DEMAND",
                    "backupKind": "SNAPSHOT",
                    "status": "SUCCESSFUL",
                    "databaseVersion": instance.body["databaseVersion"],
                    "location": input.body["location"].as_str().unwrap_or("us"),
                    "enqueuedTime": now,
                    "startTime": now,
                    "endTime": now,
                    "windowStartTime": now,
                    "selfLink": format!("{}{key}", crate::BASE),
                    "contents": self.contents(ctx, &instance.id),
                });
                let target = CrudTarget {
                    id: key,
                    name: id.clone(),
                    parent: format!("{}/backupRuns/", instance.id),
                };
                self.engine.create(sb, RUN, &target, body)?;
                let mut operation = self.operation(ctx, input, "BACKUP_VOLUME", &instance.name)?;
                operation["backupContext"] = json!({"kind": "sql#backupContext", "backupId": id});
                operation
            }
            "backupRuns.get" => {
                let instance = input.param("instance").unwrap_or_default();
                let id = input.param("id").unwrap_or_default();
                shown(self.run(ctx, &project, instance, id)?.body)
            }
            "backupRuns.list" => {
                let instance = self.instance(ctx, input)?;
                let mut runs = self.children(ctx, RUN, &format!("{}/backupRuns/", instance.id));
                runs.reverse();
                let items: Vec<Value> = runs.into_iter().map(|r| shown(r.body)).collect();
                json!({"kind": "sql#backupRunsList", "items": items})
            }
            "backupRuns.delete" => {
                let instance = input.param("instance").unwrap_or_default().to_string();
                let id = input.param("id").unwrap_or_default();
                let run = self.run(ctx, &project, &instance, id)?;
                self.engine.delete(sb, RUN, &run.id);
                self.operation(ctx, input, "DELETE_BACKUP", &instance)?
            }
            "backups.createBackup" => {
                let source = input.body["instance"].as_str().unwrap_or_default();
                let name = source.rsplit('/').next().unwrap_or_default();
                let instance = self.instance_at(ctx, &project, name)?;
                let id = digits(&self.host, 13);
                let full = format!("projects/{project}/backups/{id}");
                let mut body = json!({
                    "kind": "sql#backup",
                    "name": full,
                    "instance": instance.name,
                    "type": "ON_DEMAND",
                    "backupKind": "SNAPSHOT",
                    "state": "SUCCESSFUL",
                    "databaseVersion": instance.body["databaseVersion"],
                    "backupInterval": {"startTime": now, "endTime": now},
                    "selfLink": format!("{}{full}", crate::BASE),
                    "contents": self.contents(ctx, &instance.id),
                });
                for field in ["description", "ttlDays", "location", "expiryTime"] {
                    if !input.body[field].is_null() {
                        body[field] = input.body[field].clone();
                    }
                }
                let target = CrudTarget {
                    id: full.clone(),
                    name: id,
                    parent: format!("projects/{project}/backups/"),
                };
                self.engine.create(sb, BACKUP, &target, body)?;
                self.operation(ctx, &scoped, "BACKUP_VOLUME", &instance.name)?
            }
            "backups.listBackups" => {
                let items: Vec<Value> = self
                    .children(ctx, BACKUP, &format!("projects/{project}/backups/"))
                    .into_iter()
                    .map(|r| shown(r.body))
                    .collect();
                json!({"backups": items})
            }
            "backups.getBackup" | "backups.updateBackup" | "backups.deleteBackup" => {
                let id = format!(
                    "projects/{project}/backups/{}",
                    input.param("backupsId").unwrap_or_default()
                );
                let record = self
                    .engine
                    .get(sb, BACKUP, &id)
                    .ok_or_else(|| missing("The backup"))?;
                if op.ends_with("getBackup") {
                    return Ok(shown(record.body));
                }
                let instance = record.body["instance"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if op.ends_with("deleteBackup") {
                    self.engine.delete(sb, BACKUP, &id);
                    return self.operation(ctx, &scoped, "DELETE_BACKUP", &instance);
                }
                let mut body = record.body.clone();
                let mask = mcle_cloud_gcp::query(input, "updateMask")
                    .filter(|m| !m.is_empty())
                    .ok_or_else(|| invalid("updateMask is required."))?;
                for field in mask.split(',') {
                    let field = match field.trim() {
                        "description" => "description",
                        "expiryTime" | "expiry_time" => "expiryTime",
                        "ttlDays" | "ttl_days" => "ttlDays",
                        other => return Err(invalid(format!("Cannot update {other}."))),
                    };
                    body[field] = input.body[field].clone();
                }
                self.engine.replace(sb, record, body)?;
                self.operation(ctx, &scoped, "UPDATE_BACKUP", &instance)?
            }
            "instances.restoreBackup" => {
                let target = self.instance(ctx, input)?;
                let contents = match input.body["backup"].as_str() {
                    Some(name) => self
                        .engine
                        .get(sb, BACKUP, name)
                        .ok_or_else(|| missing("The backup"))?
                        .body["contents"]
                        .clone(),
                    None => {
                        let context = &input.body["restoreBackupContext"];
                        let id = context["backupRunId"]
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| context["backupRunId"].as_u64().map(|n| n.to_string()))
                            .ok_or_else(|| invalid("A backup to restore is required."))?;
                        let source = context["instanceId"].as_str().unwrap_or(&target.name);
                        let from = context["project"].as_str().unwrap_or(&project);
                        self.run(ctx, from, source, &id)?.body["contents"].clone()
                    }
                };
                self.put_contents(ctx, &target, &contents)?;
                self.operation(ctx, input, "RESTORE_VOLUME", &target.name)?
            }
            "instances.clone" => {
                let source = self.instance(ctx, input)?;
                let context = &input.body["cloneContext"];
                if !context["pointInTime"].is_null() || !context["binLogCoordinates"].is_null() {
                    return Err(invalid(
                        "Point-in-time clones are not supported by this emulator.",
                    ));
                }
                let name = context["destinationInstanceName"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| invalid("destinationInstanceName is required."))?;
                let mut body = source.body.clone();
                body["name"] = json!(name);
                let region = body["region"].as_str().unwrap_or_default().to_string();
                body["connectionName"] = json!(format!("{project}:{region}:{name}"));
                body["selfLink"] = json!(format!(
                    "{}projects/{project}/instances/{name}",
                    crate::BASE
                ));
                body["serverCaCert"]["instance"] = json!(name);
                body["createTime"] = json!(now);
                let target = CrudTarget {
                    id: format!("projects/{project}/instances/{name}"),
                    name: name.to_string(),
                    parent: format!("projects/{project}/instances/"),
                };
                let clone = self
                    .engine
                    .create(sb, INSTANCE, &target, body)?
                    .ok_or_else(|| {
                        error(
                            ErrorKind::Conflict,
                            "instanceAlreadyExists",
                            "The Cloud SQL instance already exists.",
                        )
                    })?;
                self.put_contents(ctx, &clone, &self.contents(ctx, &source.id))?;
                self.operation(ctx, input, "CLONE", name)?
            }
            "instances.start" | "instances.stop" => {
                let record = self.instance(ctx, input)?;
                let mut body = record.body.clone();
                let start = op.ends_with("start");
                body["settings"]["activationPolicy"] =
                    json!(if start { "ALWAYS" } else { "NEVER" });
                let name = record.name.clone();
                self.engine.replace(sb, record, body)?;
                self.operation(ctx, input, "UPDATE", &name)?
            }
            _ => return Err(CloudError::not_implemented("sql", op)),
        })
    }
}
