//! Backups and restore. A backup holds a database's schema: without an engine that is the whole
//! database. With one, MCLE cannot copy the rows out, so it refuses rather than lose them.

use crate::admin::{instance_of, strings, DATABASE, DATABASE_TYPES, DDL};
use crate::{invalid, Spanner};
use mcle_cloud_gcp::emulator::{exists, update_mask};
use mcle_cloud_gcp::lists;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

pub(crate) const BACKUP: &str = "spanner_backup";

fn time_of(v: &Value, field: &str) -> Result<OffsetDateTime, CloudError> {
    v.as_str()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .ok_or_else(|| invalid(format!("{field} must be an RFC 3339 time.")))
}

/// A backup as clients see it: the schema it holds is MCLE's own.
fn view(mut backup: Value) -> Value {
    if let Some(o) = backup.as_object_mut() {
        o.remove("_ddl");
    }
    backup
}

fn need_rows() -> CloudError {
    CloudError::new(
        ErrorKind::NotImplemented,
        "MCLE: backups copy a database's schema only, so they are not available while an engine holds its rows.",
    )
}

impl Spanner {
    /// The expiry of a new backup: at least 6 hours and at most 366 days away.
    fn expiry(&self, sent: &Value) -> Result<String, CloudError> {
        let at = time_of(sent, "expire_time")?;
        let ahead = at - self.host.clock.now();
        if ahead < Duration::hours(6) - Duration::minutes(5) || ahead > Duration::days(366) {
            return Err(invalid(
                "expire_time must be at least 6 hours and at most 366 days in the future.",
            ));
        }
        Ok(mcle_cloud_gcp::ts(at))
    }

    fn expired(&self, backup: &Value) -> bool {
        time_of(&backup["expireTime"], "expire_time").is_ok_and(|t| t <= self.host.clock.now())
    }

    pub(crate) fn backup(&self, sb: &SandboxId, name: &str) -> Result<Value, CloudError> {
        let record = self.records.get(sb, BACKUP, "Backup", name)?;
        if self.expired(&record.body) {
            self.records.0.delete(sb, BACKUP, name);
            return Err(mcle_cloud_gcp::emulator::not_found("Backup", name));
        }
        Ok(record.body)
    }

    pub(crate) fn backups_of(&self, sb: &SandboxId, instance: &str) -> Vec<Value> {
        self.records
            .children(sb, BACKUP, instance)
            .into_iter()
            .map(|r| r.body)
            .filter(|b| !self.expired(b))
            .collect()
    }

    fn store_backup(
        &self,
        ctx: &RequestContext,
        instance: &str,
        id: &str,
        backup: Value,
    ) -> Result<String, CloudError> {
        let name = format!("{instance}/backups/{id}");
        let valid = (2..=60).contains(&id.len())
            && id.starts_with(|c: char| c.is_ascii_lowercase())
            && id.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c));
        if !valid {
            return Err(invalid(format!("Invalid backup_id {id:?}.")));
        }
        let sb = &ctx.sandbox;
        if self.backup(sb, &name).is_ok() {
            return Err(exists("Backup", &name));
        }
        let mut backup = backup;
        backup["name"] = json!(name);
        self.records
            .insert(sb, BACKUP, "Backup", instance, &name, backup)?;
        Ok(name)
    }

    fn backup_done(
        &self,
        ctx: &RequestContext,
        name: &str,
        kind: &str,
        extra: Value,
    ) -> Result<OpOutput, CloudError> {
        let backup = view(self.backup(&ctx.sandbox, name)?);
        let now = self.now();
        let mut metadata = json!({
            "name": name,
            "progress": {"progressPercent": 100, "startTime": now, "endTime": now},
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            metadata[k] = v.clone();
        }
        self.operation(
            ctx,
            name,
            (format!("{DATABASE_TYPES}.Backup"), backup),
            (format!("{DATABASE_TYPES}.{kind}"), metadata),
            None,
        )
    }

    pub(crate) fn backup_op(
        &self,
        ctx: &RequestContext,
        verb: &str,
        instance: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let body = &input.body;
        let name = format!(
            "{instance}/backups/{}",
            input.param("backupsId").unwrap_or_default()
        );
        let query = |n: &str| mcle_cloud_gcp::query(input, n).unwrap_or_default();
        Ok(match verb {
            "create" => {
                self.instance(sb, instance)?;
                let database = body["database"].as_str().unwrap_or_default();
                if instance_of(database) != instance {
                    return Err(invalid("database must be in the backup's instance."));
                }
                let record = self.records.get(sb, DATABASE, "Database", database)?;
                if self.active() {
                    return Err(need_rows());
                }
                if body.get("encryptionConfig").is_some()
                    || !query("encryptionConfig.encryptionType").is_empty()
                        && query("encryptionConfig.encryptionType") != "GOOGLE_DEFAULT_ENCRYPTION"
                {
                    return Err(CloudError::new(
                        ErrorKind::NotImplemented,
                        "MCLE: customer-managed encryption of backups is not implemented.",
                    ));
                }
                let expire = self.expiry(&body["expireTime"])?;
                let now = self.now();
                let version = match body.get("versionTime") {
                    Some(v) => {
                        let at = time_of(v, "version_time")?;
                        if at > self.host.clock.now() {
                            return Err(invalid("version_time cannot be in the future."));
                        }
                        // Only the current schema is kept.
                        if at < self.host.clock.now() - Duration::hours(1) {
                            return Err(invalid(
                                "version_time is older than the database's version retention period.",
                            ));
                        }
                        mcle_cloud_gcp::ts(at)
                    }
                    None => now.clone(),
                };
                let ddl = self.records.get(sb, DDL, "Database", database)?;
                let backup = json!({
                    "database": database,
                    "state": "READY",
                    "createTime": now,
                    "expireTime": expire,
                    "versionTime": version,
                    "sizeBytes": "0",
                    "databaseDialect": record.body["databaseDialect"],
                    "_ddl": ddl.body["statements"],
                });
                let name = self.store_backup(ctx, instance, query("backupId"), backup)?;
                self.backup_done(
                    ctx,
                    &name,
                    "CreateBackupMetadata",
                    json!({"database": database}),
                )?
            }
            "copy" => {
                self.instance(sb, instance)?;
                let source = body["sourceBackup"].as_str().unwrap_or_default();
                let mut backup = self.backup(sb, source)?;
                backup["expireTime"] = json!(self.expiry(&body["expireTime"])?);
                backup["createTime"] = json!(self.now());
                let id = body["backupId"].as_str().unwrap_or_default();
                let name = self.store_backup(ctx, instance, id, backup)?;
                self.backup_done(
                    ctx,
                    &name,
                    "CopyBackupMetadata",
                    json!({"sourceBackup": source}),
                )?
            }
            "get" => OpOutput::json(view(self.backup(sb, &name)?)),
            "list" => {
                self.instance(sb, instance)?;
                let all = self
                    .backups_of(sb, instance)
                    .into_iter()
                    .map(view)
                    .collect();
                OpOutput::json(lists::page(input, "backups", all)?)
            }
            "patch" => {
                self.backup(sb, &name)?;
                let record = self.records.get(sb, BACKUP, "Backup", &name)?;
                if update_mask(input) != ["expireTime"] {
                    return Err(invalid(
                        "Only expire_time can be updated: update_mask must name it.",
                    ));
                }
                let mut updated = record.body.clone();
                let sent = body.get("backup").unwrap_or(body);
                updated["expireTime"] = json!(self.expiry(&sent["expireTime"])?);
                let record = self.records.0.replace(sb, record, updated)?;
                OpOutput::json(view(record.body))
            }
            "delete" => {
                self.backup(sb, &name)?;
                self.records.0.delete(sb, BACKUP, &name);
                OpOutput::json(json!({}))
            }
            _ => return Err(CloudError::not_implemented("spanner", &ctx.op)),
        })
    }

    pub(crate) async fn restore(
        &self,
        ctx: &RequestContext,
        instance: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let target = self.instance(sb, instance)?;
        let source = body["backup"].as_str().unwrap_or_default();
        let backup = self.backup(sb, source)?;
        if self.instance(sb, instance_of_backup(source))?["config"] != target["config"] {
            return Err(invalid(
                "A backup can only be restored to an instance with the same configuration.",
            ));
        }
        if body.get("encryptionConfig").is_some() {
            return Err(CloudError::new(
                ErrorKind::NotImplemented,
                "MCLE: customer-managed encryption is not implemented.",
            ));
        }
        if self.active() {
            return Err(need_rows());
        }
        let id = body["databaseId"].as_str().unwrap_or_default();
        if !crate::admin::valid_id(id, 2..=30, true) {
            return Err(invalid(format!("Invalid database_id {id:?}.")));
        }
        let name = format!("{instance}/databases/{id}");
        if self.records.0.get(sb, DATABASE, &name).is_some() {
            return Err(exists("Database", &name));
        }
        let info = json!({
            "backup": source,
            "sourceDatabase": backup["database"],
            "createTime": backup["createTime"],
            "versionTime": backup["versionTime"],
        });
        let database = json!({
            "name": name,
            "state": "READY",
            "createTime": self.now(),
            "databaseDialect": backup["databaseDialect"],
            "versionRetentionPeriod": "1h",
            "restoreInfo": {"sourceType": "BACKUP", "backupInfo": info},
        });
        let records = &self.records;
        let database = records.insert(sb, DATABASE, "Database", instance, &name, database)?;
        let ddl = json!({ "statements": strings(&backup["_ddl"]) });
        records.insert(sb, DDL, "Database", instance, &name, ddl)?;
        let now = self.now();
        self.operation(
            ctx,
            &name,
            (format!("{DATABASE_TYPES}.Database"), database),
            (
                format!("{DATABASE_TYPES}.RestoreDatabaseMetadata"),
                json!({
                    "name": name,
                    "sourceType": "BACKUP",
                    "backupInfo": info,
                    "progress": {"progressPercent": 100, "startTime": now, "endTime": now},
                }),
            ),
            None,
        )
    }
}

fn instance_of_backup(backup: &str) -> &str {
    backup.rsplit_once("/backups/").map_or("", |(i, _)| i)
}
