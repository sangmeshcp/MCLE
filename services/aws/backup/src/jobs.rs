//! On-demand backup and restore jobs of DynamoDB tables, and their recovery points.

use crate::{add_tags, invalid, listing, location, missing, text, Backup, Record};
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{CloudError, OpInput, RequestContext, ResourceId};
use serde_json::{json, Value};

const POINT: &str = "point";
const BACKUP_JOB: &str = "backupjob";
const RESTORE_JOB: &str = "restorejob";

/// Points are stored under their ARN, which is not usable as a key as it stands.
fn point_id(arn: &str) -> String {
    arn.replace('/', "|")
}

impl Backup {
    async fn dynamodb(
        &self,
        ctx: &RequestContext,
        resource: &str,
        op: &'static str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let (account, region) = location(ctx);
        let who = As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "backup".into(),
                region,
                account,
                resource: "*".into(),
            },
            depth: 1,
        };
        let call = Call::new("dynamodb", op, body);
        let out = targets::invoke(&self.host, who, resource, call).await?;
        Ok(targets::response_json(&out))
    }

    fn point(&self, ctx: &RequestContext, arn: &str) -> Result<Record, CloudError> {
        self.get(ctx, POINT, &point_id(arn))
            .ok_or_else(|| missing("Recovery point", arn))
    }

    pub(crate) async fn start_backup(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let vault = text(&b["BackupVaultName"]);
        let vault_arn = self.vault(ctx, vault)?.view["BackupVaultArn"].clone();
        for member in [
            "Lifecycle",
            "BackupOptions",
            "Index",
            "LogicallyAirGappedBackupVaultArn",
        ] {
            if !b[member].is_null() {
                return Err(invalid(format!("MCLE does not support {member}")));
            }
        }
        let token = text(&b["IdempotencyToken"]);
        if !token.is_empty() {
            let made = self
                .all(ctx, BACKUP_JOB)
                .into_iter()
                .find(|(_, j)| j.settings.get("token").is_some_and(|t| t == token));
            if let Some((_, job)) = made {
                return Ok(json!({
                    "BackupJobId": job.view["BackupJobId"],
                    "RecoveryPointArn": job.view["RecoveryPointArn"],
                    "CreationDate": job.view["CreationDate"], "IsParent": false,
                }));
            }
        }
        let resource = text(&b["ResourceArn"]);
        let (account, region) = location(ctx);
        let table = resource
            .strip_prefix(&format!("arn:aws:dynamodb:{region}:{account}:table/"))
            .filter(|t| !t.is_empty() && !t.contains('/'))
            .ok_or_else(|| {
                invalid("MCLE can back up only DynamoDB tables of this account and region")
            })?;
        let role = text(&b["IamRoleArn"]);
        targets::pass_role(&self.host, ctx, role, "backup.amazonaws.com").await?;
        let mut tags = serde_json::Map::new();
        add_tags(&mut tags, &b["RecoveryPointTags"])?;
        let id = self.host.ids.uuid().to_string();
        let made = self
            .dynamodb(
                ctx,
                resource,
                "CreateBackup",
                json!({ "TableName": table, "BackupName": format!("awsbackup-{id}") }),
            )
            .await?;
        let details = &made["BackupDetails"];
        let arn = text(&details["BackupArn"]).to_string();
        if arn.is_empty() {
            return Err(CloudError::internal("DynamoDB made no backup"));
        }
        let now = self.now();
        let size = &details["BackupSizeBytes"];
        let point = Record {
            view: json!({
                "RecoveryPointArn": arn, "BackupVaultName": vault,
                "BackupVaultArn": vault_arn, "ResourceArn": resource, "ResourceName": table,
                "ResourceType": "DynamoDB", "Status": "COMPLETED", "IamRoleArn": role,
                "CreationDate": now, "CompletionDate": now, "BackupSizeInBytes": size,
                "IsEncrypted": true,
            }),
            tags,
            ..Record::default()
        };
        self.put(ctx, POINT, &point_id(&arn), &point)?;
        let mut job = Record {
            view: json!({
                "BackupJobId": id, "BackupVaultName": vault, "BackupVaultArn": vault_arn,
                "RecoveryPointArn": arn, "ResourceArn": resource, "ResourceName": table,
                "ResourceType": "DynamoDB", "State": "COMPLETED", "PercentDone": "100.0",
                "IamRoleArn": role, "CreationDate": now, "CompletionDate": now,
                "BackupSizeInBytes": size, "BytesTransferred": size,
                "AccountId": account, "IsParent": false,
            }),
            ..Record::default()
        };
        job.settings.insert("token".into(), json!(token));
        self.put(ctx, BACKUP_JOB, &id, &job)?;
        Ok(json!({
            "BackupJobId": id, "RecoveryPointArn": arn, "CreationDate": now, "IsParent": false,
        }))
    }

    pub(crate) async fn start_restore(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let point = self.point(ctx, text(&b["RecoveryPointArn"]))?;
        let metadata = b["Metadata"]
            .as_object()
            .ok_or_else(|| invalid("Metadata is required"))?;
        let mut table = "";
        for (k, v) in metadata {
            if !k.eq_ignore_ascii_case("TargetTableName") {
                return Err(invalid(format!(
                    "MCLE restores only TargetTableName, not {k}"
                )));
            }
            table = text(v);
        }
        if table.is_empty() {
            return Err(invalid("Metadata needs TargetTableName"));
        }
        if b["CopySourceTagsToRestoredResource"] == true {
            return Err(invalid("MCLE does not copy tags to restored tables"));
        }
        let role = text(&b["IamRoleArn"]);
        if !role.is_empty() {
            targets::pass_role(&self.host, ctx, role, "backup.amazonaws.com").await?;
        }
        let source = text(&point.view["ResourceArn"]).to_string();
        let arn = &point.view["RecoveryPointArn"];
        let made = self
            .dynamodb(
                ctx,
                &source,
                "RestoreTableFromBackup",
                json!({ "BackupArn": arn, "TargetTableName": table }),
            )
            .await?;
        let id = self.host.ids.uuid().to_string();
        let now = self.now();
        let (account, region) = location(ctx);
        let created = match made["TableDescription"]["TableArn"].as_str() {
            Some(a) => a.to_string(),
            None => format!("arn:aws:dynamodb:{region}:{account}:table/{table}"),
        };
        let job = Record {
            view: json!({
                "RestoreJobId": id, "AccountId": account, "RecoveryPointArn": arn,
                "SourceResourceArn": source, "BackupVaultArn": point.view["BackupVaultArn"],
                "ResourceType": "DynamoDB", "Status": "COMPLETED", "PercentDone": "100.0",
                "CreatedResourceArn": created, "IamRoleArn": role,
                "BackupSizeInBytes": point.view["BackupSizeInBytes"],
                "RecoveryPointCreationDate": point.view["CreationDate"],
                "CreationDate": now, "CompletionDate": now,
            }),
            ..Record::default()
        };
        self.put(ctx, RESTORE_JOB, &id, &job)?;
        Ok(json!({ "RestoreJobId": id }))
    }

    pub(crate) async fn delete_point(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let arn = input.param("RecoveryPointArn").unwrap_or_default();
        let point = self.point(ctx, arn)?;
        if point.view["BackupVaultName"] != input.param("BackupVaultName").unwrap_or_default() {
            return Err(missing("Recovery point", arn));
        }
        let resource = text(&point.view["ResourceArn"]).to_string();
        let deleted = self
            .dynamodb(ctx, &resource, "DeleteBackup", json!({ "BackupArn": arn }))
            .await;
        // The backup may already have been deleted through DynamoDB.
        if let Err(e) = deleted {
            if e.code != "BackupNotFoundException" {
                return Err(e);
            }
        }
        self.delete(ctx, POINT, &point_id(arn));
        Ok(json!({}))
    }

    pub(crate) fn job_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Value, CloudError>> {
        let vault = input.param("BackupVaultName").unwrap_or_default();
        Some(match op {
            "DescribeRecoveryPoint" => {
                let arn = input.param("RecoveryPointArn").unwrap_or_default();
                self.point(ctx, arn)
                    .and_then(|p| match p.view["BackupVaultName"] == vault {
                        true => Ok(p.view),
                        false => Err(missing("Recovery point", arn)),
                    })
            }
            "ListRecoveryPointsByBackupVault" => self.vault(ctx, vault).and_then(|_| {
                let items = self
                    .all(ctx, POINT)
                    .into_iter()
                    .filter(|(_, p)| {
                        p.view["BackupVaultName"] == vault
                            && input
                                .query("resourceArn")
                                .is_none_or(|a| p.view["ResourceArn"] == a)
                            && input
                                .query("resourceType")
                                .is_none_or(|t| p.view["ResourceType"] == t)
                    })
                    .map(|(k, p)| (k, p.view))
                    .collect();
                listing(input, "RecoveryPoints", items)
            }),
            "ListRecoveryPointsByResource" => {
                let resource = input.param("ResourceArn").unwrap_or_default();
                let items = self
                    .all(ctx, POINT)
                    .into_iter()
                    .filter(|(_, p)| p.view["ResourceArn"] == resource)
                    .map(|(k, p)| (k, p.view))
                    .collect();
                listing(input, "RecoveryPoints", items)
            }
            "DescribeBackupJob" => {
                let id = input.param("BackupJobId").unwrap_or_default();
                self.get(ctx, BACKUP_JOB, id)
                    .map(|j| j.view)
                    .ok_or_else(|| missing("Backup job", id))
            }
            "DescribeRestoreJob" => {
                let id = input.param("RestoreJobId").unwrap_or_default();
                self.get(ctx, RESTORE_JOB, id)
                    .map(|j| j.view)
                    .ok_or_else(|| missing("Restore job", id))
            }
            "ListBackupJobs" => {
                let filters = [
                    ("state", "State"),
                    ("backupVaultName", "BackupVaultName"),
                    ("resourceArn", "ResourceArn"),
                    ("resourceType", "ResourceType"),
                ];
                self.jobs(ctx, input, BACKUP_JOB, "BackupJobs", &filters)
            }
            "ListRestoreJobs" => {
                let filters = [("status", "Status"), ("resourceType", "ResourceType")];
                self.jobs(ctx, input, RESTORE_JOB, "RestoreJobs", &filters)
            }
            _ => return None,
        })
    }

    fn jobs(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        kind: &str,
        member: &str,
        filters: &[(&str, &str)],
    ) -> Result<Value, CloudError> {
        let items = self
            .all(ctx, kind)
            .into_iter()
            .filter(|(_, j)| {
                filters
                    .iter()
                    .all(|(q, m)| input.query(q).is_none_or(|v| j.view[*m] == v))
            })
            .map(|(k, j)| (k, j.view))
            .collect();
        listing(input, member, items)
    }
}
