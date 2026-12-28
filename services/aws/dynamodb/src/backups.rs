//! On-demand backups, restores and table resource policies.

use crate::{err, invalid, scope, DynamoDb, Table};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{CloudError, OpInput, RequestContext, Store};
use serde_json::{json, Value};

const BACKUPS: &str = "dynamodb-backups";

/// Table settings a restored table takes from its source.
const SCHEMA: [&str; 6] = [
    "AttributeDefinitions",
    "KeySchema",
    "GlobalSecondaryIndexes",
    "LocalSecondaryIndexes",
    "BillingMode",
    "ProvisionedThroughput",
];

fn backup_missing(arn: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "BackupNotFoundException",
        format!("Backup not found: {arn}"),
    )
}

fn table_missing(name: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "TableNotFoundException",
        format!("Table not found: {name}"),
    )
}

/// What a backup or a restore copies: the schema and every item.
fn schema(table: &Value) -> Value {
    let mut out = json!({});
    for k in SCHEMA {
        if let Some(v) = table.get(k).filter(|v| !v.is_null()) {
            out[k] = v.clone();
        }
    }
    for field in ["GlobalSecondaryIndexes", "LocalSecondaryIndexes"] {
        for i in out[field].as_array_mut().into_iter().flatten() {
            if let Some(o) = i.as_object_mut() {
                o.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "IndexName" | "KeySchema" | "Projection" | "ProvisionedThroughput"
                    )
                });
            }
        }
    }
    out
}

impl DynamoDb {
    fn backups(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), BACKUPS)
    }

    fn named(&self, ctx: &RequestContext, name: &str) -> Result<Table, CloudError> {
        self.table(ctx, name).map_err(|e| match e.kind {
            ErrorKind::NotFound => table_missing(name),
            _ => e,
        })
    }

    fn items_of(&self, ctx: &RequestContext, table: &str) -> Result<Vec<Value>, CloudError> {
        let mut out = Vec::new();
        let mut page = json!({"TableName": table});
        loop {
            let mut got = self.items_op(ctx, "Scan", &page)?;
            if let Some(a) = got["Items"].as_array_mut() {
                out.append(a);
            }
            match got.get("LastEvaluatedKey") {
                Some(k) => page["ExclusiveStartKey"] = k.clone(),
                None => return Ok(out),
            }
        }
    }

    fn stored_backup(&self, ctx: &RequestContext, arn: &str) -> Result<Value, CloudError> {
        let (account, region) = scope(ctx);
        let here = format!("arn:aws:dynamodb:{region}:{account}:table/");
        self.backups()
            .get(&ctx.sandbox, arn)
            .filter(|_| arn.starts_with(&here))
            .ok_or_else(|| backup_missing(arn))
    }

    pub(crate) async fn backup_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let backups = self.backups();
        let description =
            |b: &Value| json!({"BackupDetails": b["details"], "SourceTableDetails": b["source"]});
        Ok(match op {
            "CreateBackup" => {
                let name = body["BackupName"].as_str().unwrap_or_default();
                if name.len() < 3 {
                    return Err(invalid("BackupName must be at least 3 characters long"));
                }
                let asked = body["TableName"].as_str().unwrap_or_default();
                let t = self.named(ctx, asked)?;
                let items = self.items_of(ctx, &t.name)?;
                let now = self.host.clock.now();
                let millis = now.unix_timestamp() * 1000 + i64::from(now.millisecond());
                let id = self.host.ids.alnum(8).to_ascii_lowercase();
                let arn = format!("{}/backup/{millis:014}-{id}", t.arn);
                let size = serde_json::to_vec(&items).map_or(0, |v| v.len());
                let details = json!({
                    "BackupArn": arn, "BackupName": name, "BackupStatus": "AVAILABLE",
                    "BackupType": "USER", "BackupCreationDateTime": now.unix_timestamp(),
                    "BackupSizeBytes": size,
                });
                let r = &t.record.body;
                let source = json!({
                    "TableName": t.name, "TableArn": t.arn, "TableId": r["TableId"],
                    "KeySchema": r["KeySchema"], "ItemCount": items.len(),
                    "TableSizeBytes": size, "TableCreationDateTime": now.unix_timestamp(),
                    "ProvisionedThroughput": r.get("ProvisionedThroughput").cloned()
                        .unwrap_or_else(|| json!({"ReadCapacityUnits": 0, "WriteCapacityUnits": 0})),
                });
                let record = json!({"details": details, "source": source,
                                    "schema": schema(r), "items": items});
                backups
                    .put(&ctx.sandbox, &arn, &record)
                    .map_err(|e| CloudError::internal(e.to_string()))?;
                json!({ "BackupDetails": details })
            }
            "DescribeBackup" => {
                let b = self.stored_backup(ctx, body["BackupArn"].as_str().unwrap_or_default())?;
                json!({ "BackupDescription": description(&b) })
            }
            "DeleteBackup" => {
                let arn = body["BackupArn"].as_str().unwrap_or_default();
                let mut b = self.stored_backup(ctx, arn)?;
                backups.delete(&ctx.sandbox, arn);
                b["details"]["BackupStatus"] = json!("DELETED");
                json!({ "BackupDescription": description(&b) })
            }
            "ListBackups" => {
                if matches!(body["BackupType"].as_str(), Some("SYSTEM" | "AWS_BACKUP")) {
                    return Ok(json!({"BackupSummaries": []}));
                }
                let (account, region) = scope(ctx);
                let prefix = match body["TableName"].as_str() {
                    Some(n) => {
                        let name = Self::table_id(ctx, n);
                        let name = name.rsplit('/').next().unwrap_or_default();
                        format!("arn:aws:dynamodb:{region}:{account}:table/{name}/backup/")
                    }
                    None => format!("arn:aws:dynamodb:{region}:{account}:table/"),
                };
                let bound = |k: &str| body[k].as_f64();
                let limit = body["Limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
                let after = body["ExclusiveStartBackupArn"].as_str().unwrap_or_default();
                let mut all = backups.list(&ctx.sandbox, &prefix);
                all.sort_by(|a, b| a.0.cmp(&b.0));
                let mut found: Vec<Value> = all
                    .into_iter()
                    .filter(|(arn, _)| arn.as_str() > after)
                    .filter(|(_, b)| {
                        let at = b["details"]["BackupCreationDateTime"]
                            .as_f64()
                            .unwrap_or(0.0);
                        bound("TimeRangeLowerBound").is_none_or(|l| at >= l)
                            && bound("TimeRangeUpperBound").is_none_or(|u| at < u)
                    })
                    .take(limit + 1)
                    .map(|(_, b)| {
                        let mut s = b["details"].clone();
                        for k in ["TableName", "TableArn", "TableId"] {
                            s[k] = b["source"][k].clone();
                        }
                        s
                    })
                    .collect();
                let more = found.len() > limit;
                found.truncate(limit);
                let last = found.last().map(|s| s["BackupArn"].clone());
                let mut out = json!({ "BackupSummaries": found });
                if let (true, Some(last)) = (more, last) {
                    out["LastEvaluatedBackupArn"] = last;
                }
                out
            }
            "RestoreTableFromBackup" => {
                let arn = body["BackupArn"].as_str().unwrap_or_default();
                let b = self.stored_backup(ctx, arn)?;
                let items = b["items"].as_array().cloned().unwrap_or_default();
                let summary = json!({
                    "SourceBackupArn": arn, "SourceTableArn": b["source"]["TableArn"],
                    "RestoreInProgress": false,
                    "RestoreDateTime": b["details"]["BackupCreationDateTime"],
                });
                self.restore(ctx, body, b["schema"].clone(), items, summary)
                    .await?
            }
            "RestoreTableToPointInTime" => {
                let asked = body["SourceTableName"]
                    .as_str()
                    .or_else(|| body["SourceTableArn"].as_str())
                    .unwrap_or_default();
                let t = self.named(ctx, asked)?;
                if t.record.body["_Pitr"]["PointInTimeRecoveryEnabled"] != true {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "PointInTimeRecoveryUnavailableException",
                        "Point in time recovery is not enabled for the source table",
                    ));
                }
                if body["UseLatestRestorableTime"] != true || !body["RestoreDateTime"].is_null() {
                    return Err(invalid(
                        "MCLE keeps no history: restore with UseLatestRestorableTime",
                    ));
                }
                let items = self.items_of(ctx, &t.name)?;
                let summary = json!({
                    "SourceTableArn": t.arn, "RestoreInProgress": false,
                    "RestoreDateTime": self.host.clock.now().unix_timestamp(),
                });
                self.restore(ctx, body, schema(&t.record.body), items, summary)
                    .await?
            }
            _ => return Err(CloudError::not_implemented("dynamodb", op)),
        })
    }

    async fn restore(
        &self,
        ctx: &RequestContext,
        body: &Value,
        mut create: Value,
        items: Vec<Value>,
        summary: Value,
    ) -> Result<Value, CloudError> {
        if !body["SSESpecificationOverride"].is_null()
            || !body["OnDemandThroughputOverride"].is_null()
        {
            return Err(invalid(
                "MCLE does not support this override on a restored table",
            ));
        }
        for (from, to) in [
            ("BillingModeOverride", "BillingMode"),
            ("GlobalSecondaryIndexOverride", "GlobalSecondaryIndexes"),
            ("LocalSecondaryIndexOverride", "LocalSecondaryIndexes"),
            ("ProvisionedThroughputOverride", "ProvisionedThroughput"),
        ] {
            if let Some(v) = body.get(from).filter(|v| !v.is_null()) {
                create[to] = v.clone();
            }
        }
        for field in ["GlobalSecondaryIndexes", "LocalSecondaryIndexes"] {
            if create[field].as_array().is_some_and(Vec::is_empty) {
                if let Some(o) = create.as_object_mut() {
                    o.remove(field);
                }
            }
        }
        // An index left out of an override takes its key attributes with it.
        let used: Vec<Value> = ["GlobalSecondaryIndexes", "LocalSecondaryIndexes"]
            .iter()
            .flat_map(|f| create[*f].as_array().into_iter().flatten())
            .chain([&create])
            .flat_map(|i| i["KeySchema"].as_array().into_iter().flatten())
            .map(|k| k["AttributeName"].clone())
            .collect();
        if let Some(defs) = create["AttributeDefinitions"].as_array_mut() {
            defs.retain(|d| used.contains(&d["AttributeName"]));
        }
        let target = body["TargetTableName"].as_str().unwrap_or_default();
        if target.is_empty() {
            return Err(invalid("TargetTableName is required"));
        }
        if self.table(ctx, target).is_ok() {
            return Err(err(
                ErrorKind::AlreadyExists,
                "TableAlreadyExistsException",
                format!("Table already exists: {target}"),
            ));
        }
        create["TableName"] = json!(target);
        let meta = crate::gen::OPS
            .iter()
            .find(|m| m.name == "CreateTable")
            .ok_or_else(|| CloudError::internal("CreateTable missing"))?;
        self.create_check(&create)?;
        let input = OpInput {
            body: create,
            ..OpInput::default()
        };
        // The shape of the answer follows the request's operation.
        let creating = RequestContext {
            op: "CreateTable".into(),
            ..ctx.clone()
        };
        let mut out = self.generic.serve(&creating, meta, input).await?;
        self.after_create(&creating, &mut out)?;
        for item in items {
            self.items_op(ctx, "PutItem", &json!({"TableName": target, "Item": item}))?;
        }
        let t = self.table(ctx, target)?;
        let mut record = t.record.body.clone();
        record["RestoreSummary"] = summary;
        let record = self.save(ctx, t.record, record)?;
        match out.body {
            Body::Json(_) => Ok(json!({"TableDescription": self.describe(ctx, &record.body)})),
            _ => Err(CloudError::internal("CreateTable returned no description")),
        }
    }

    pub(crate) fn resource_policy(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let _tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let arn = body["ResourceArn"].as_str().unwrap_or_default();
        if !arn.starts_with("arn:") || arn.contains("/stream/") || arn.contains("/index/") {
            return Err(invalid(
                "MCLE supports resource policies on tables, named by table ARN",
            ));
        }
        let t = self.table(ctx, arn)?;
        let current = t.record.body["_ResourcePolicy"].clone();
        let revision = t.record.body["_PolicyRevision"].clone();
        let absent = || {
            err(
                ErrorKind::NotFound,
                "PolicyNotFoundException",
                "Resource-based policy not found for the provided ResourceArn",
            )
        };
        let expected = body["ExpectedRevisionId"].as_str();
        let stale = expected.is_some_and(|e| match e {
            "NO_POLICY" => !current.is_null(),
            e => revision.as_str() != Some(e),
        });
        if op != "GetResourcePolicy" && stale {
            return Err(absent());
        }
        let mut record = t.record.body.clone();
        Ok(match op {
            "GetResourcePolicy" => {
                if current.is_null() {
                    return Err(absent());
                }
                json!({"Policy": current, "RevisionId": revision})
            }
            "PutResourcePolicy" => {
                let policy = body["Policy"].as_str().unwrap_or_default();
                if !valid_policy(policy) {
                    return Err(invalid("Invalid resource-based policy"));
                }
                let revision = self.host.ids.uuid().to_string();
                record["_ResourcePolicy"] = json!(policy);
                record["_PolicyRevision"] = json!(revision);
                self.save(ctx, t.record, record)?;
                json!({ "RevisionId": revision })
            }
            _ => {
                if current.is_null() {
                    return Ok(json!({}));
                }
                if let Some(o) = record.as_object_mut() {
                    o.remove("_ResourcePolicy");
                    o.remove("_PolicyRevision");
                }
                self.save(ctx, t.record, record)?;
                json!({ "RevisionId": revision })
            }
        })
    }
}

pub(crate) fn valid_policy(policy: &str) -> bool {
    policy.len() <= 20 * 1024
        && serde_json::from_str::<Value>(policy)
            .is_ok_and(|d| d["Statement"].is_array() || d["Statement"].is_object())
}
