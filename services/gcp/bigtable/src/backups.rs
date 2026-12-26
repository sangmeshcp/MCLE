//! Table backups and restore. A backup holds a table's schema: without an engine that is the
//! whole table. With one, MCLE cannot copy the rows out, so it refuses rather than lose them.

use crate::admin::{CLUSTER, TABLE};
use crate::{invalid, Bigtable};
use mcle_cloud_gcp::emulator::{exists, not_found, update_mask};
use mcle_cloud_gcp::lists;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

pub(crate) const BACKUP: &str = "bigtable_backup";

fn time_of(v: &Value) -> Result<OffsetDateTime, CloudError> {
    v.as_str()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .ok_or_else(|| invalid("expire_time must be an RFC 3339 time."))
}

/// A backup as clients see it.
fn view(mut backup: Value) -> Value {
    if let Some(o) = backup.as_object_mut() {
        o.remove("_table");
    }
    backup
}

impl Bigtable {
    fn need_no_rows(&self) -> Result<(), CloudError> {
        if self.active() {
            return Err(CloudError::new(
                ErrorKind::NotImplemented,
                "MCLE: backups copy a table's schema only, so they are not available while an engine holds its rows.",
            ));
        }
        Ok(())
    }

    /// At least 6 hours and at most 90 days away.
    fn expiry(&self, sent: &Value) -> Result<String, CloudError> {
        let at = time_of(sent)?;
        let ahead = at - self.host.clock.now();
        if ahead < Duration::hours(6) - Duration::minutes(5) || ahead > Duration::days(90) {
            return Err(invalid(
                "expire_time must be at least 6 hours and at most 90 days in the future.",
            ));
        }
        Ok(mcle_cloud_gcp::ts(at))
    }

    fn expired(&self, backup: &Value) -> bool {
        time_of(&backup["expireTime"]).is_ok_and(|t| t <= self.host.clock.now())
    }

    fn backup(&self, sb: &SandboxId, name: &str) -> Result<Value, CloudError> {
        let record = self.records.get(sb, BACKUP, "Backup", name)?;
        if self.expired(&record.body) {
            self.records.0.delete(sb, BACKUP, name);
            return Err(not_found("Backup", name));
        }
        Ok(record.body)
    }

    /// The backups of a cluster, or with the cluster `-` of every cluster of the instance.
    pub(crate) fn backups_of(&self, sb: &SandboxId, cluster: &str) -> Vec<Value> {
        let all = match cluster.strip_suffix("-") {
            Some(prefix) if prefix.ends_with('/') => self.records.0.list(sb, BACKUP, prefix),
            _ => self.records.children(sb, BACKUP, cluster),
        };
        all.into_iter()
            .map(|r| r.body)
            .filter(|b| !self.expired(b))
            .collect()
    }

    fn store_backup(
        &self,
        ctx: &RequestContext,
        cluster: &str,
        id: &str,
        mut backup: Value,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        self.records.get(sb, CLUSTER, "Cluster", cluster)?;
        let valid = (1..=50).contains(&id.len())
            && id.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'));
        if !valid {
            return Err(invalid(format!("Invalid backup_id {id:?}.")));
        }
        let name = format!("{cluster}/backups/{id}");
        if self.backup(sb, &name).is_ok() {
            return Err(exists("Backup", &name));
        }
        backup["name"] = json!(name);
        backup["state"] = json!("READY");
        backup["startTime"] = json!(self.now());
        backup["endTime"] = json!(self.now());
        backup["sizeBytes"] = json!("0");
        self.records
            .insert(sb, BACKUP, "Backup", cluster, &name, backup)
    }

    pub(crate) async fn backup_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let instance = format!(
            "projects/{}/instances/{}",
            input.param("projectsId").unwrap_or_default(),
            input.param("instancesId").unwrap_or_default()
        );
        let cluster = format!(
            "{instance}/clusters/{}",
            input.param("clustersId").unwrap_or_default()
        );
        let name = format!(
            "{cluster}/backups/{}",
            input.param("backupsId").unwrap_or_default()
        );
        let body = &input.body;
        Ok(match op.rsplit('.').next().unwrap_or(op) {
            "create" => {
                self.need_no_rows()?;
                let id = input.query("backupId").unwrap_or_default();
                let source = body["sourceTable"].as_str().unwrap_or_default();
                if !source.starts_with(&format!("{instance}/tables/")) {
                    return Err(invalid("source_table must be a table of this instance."));
                }
                let table = self.records.get(sb, TABLE, "Table", source)?.body;
                let kind = match body["backupType"].as_str() {
                    None | Some("BACKUP_TYPE_UNSPECIFIED") => "STANDARD",
                    Some(k @ ("STANDARD" | "HOT")) => k,
                    Some(other) => return Err(invalid(format!("Unknown backup_type {other:?}."))),
                };
                let mut backup = json!({
                    "sourceTable": source,
                    "expireTime": self.expiry(&body["expireTime"])?,
                    "backupType": kind,
                    "_table": table,
                });
                if !body["hotToStandardTime"].is_null() {
                    if kind != "HOT" {
                        return Err(invalid("hot_to_standard_time is only for HOT backups."));
                    }
                    backup["hotToStandardTime"] = body["hotToStandardTime"].clone();
                }
                let backup = view(self.store_backup(ctx, &cluster, id, backup)?);
                let meta = json!({
                    "name": backup["name"], "sourceTable": source,
                    "startTime": backup["startTime"], "endTime": backup["endTime"],
                });
                self.operation(
                    ctx,
                    &cluster,
                    ("Backup", &backup),
                    ("CreateBackupMetadata", meta),
                )?
            }
            "copy" => {
                self.need_no_rows()?;
                let source = body["sourceBackup"].as_str().unwrap_or_default();
                let mut backup = self.backup(sb, source)?;
                backup["expireTime"] = json!(self.expiry(&body["expireTime"])?);
                backup["sourceBackup"] = json!(source);
                let id = body["backupId"].as_str().unwrap_or_default();
                let backup = view(self.store_backup(ctx, &cluster, id, backup)?);
                let meta = json!({"name": backup["name"], "sourceBackupInfo": {"backup": source}});
                self.operation(
                    ctx,
                    &cluster,
                    ("Backup", &backup),
                    ("CopyBackupMetadata", meta),
                )?
            }
            "get" => OpOutput::json(view(self.backup(sb, &name)?)),
            "list" => {
                if !cluster.ends_with("/clusters/-") {
                    self.records.get(sb, CLUSTER, "Cluster", &cluster)?;
                }
                let all = self
                    .backups_of(sb, &cluster)
                    .into_iter()
                    .map(view)
                    .collect();
                OpOutput::json(lists::page(input, "backups", all)?)
            }
            "patch" => {
                self.backup(sb, &name)?;
                if update_mask(input) != ["expireTime"] {
                    return Err(invalid("only expire_time can be updated"));
                }
                let rec = self.records.get(sb, BACKUP, "Backup", &name)?;
                let mut updated = rec.body.clone();
                updated["expireTime"] = json!(self.expiry(&body["expireTime"])?);
                OpOutput::json(view(self.records.0.replace(sb, rec, updated)?.body))
            }
            "delete" => {
                self.backup(sb, &name)?;
                self.records.0.delete(sb, BACKUP, &name);
                OpOutput::json(json!({}))
            }
            "restore" => {
                self.need_no_rows()?;
                let source = body["backup"].as_str().unwrap_or_default();
                let backup = self.backup(sb, source)?;
                let id = body["tableId"].as_str().unwrap_or_default();
                let request = json!({"tableId": id, "table": backup["_table"]});
                self.create_table(ctx, &instance, &request).await?;
                let table = format!("{instance}/tables/{id}");
                let restored = self.records.get(sb, TABLE, "Table", &table)?.body;
                let meta = json!({
                    "name": table, "sourceType": "BACKUP",
                    "backupInfo": {"backup": source, "sourceTable": backup["sourceTable"]},
                });
                self.operation(
                    ctx,
                    &table,
                    ("Table", &restored),
                    ("RestoreTableMetadata", meta),
                )?
            }
            _ => return Err(CloudError::not_implemented("bigtable", op)),
        })
    }
}
