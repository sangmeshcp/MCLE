//! Events, the orderable option catalogue, copies, restores from snapshots, cluster reboot and
//! read replica promotion.

use crate::*;
use mcle_sdk::crud::CrudTarget;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const EVENT: &str = "db-event";
/// How long events are kept and can be described, in minutes.
const RETENTION: i64 = 14 * 24 * 60;

const AURORA_CLASSES: &[&str] = &[
    "db.t3.medium",
    "db.t4g.medium",
    "db.r5.large",
    "db.r6g.large",
    "db.r6i.large",
];
const CLASSES: &[&str] = &[
    "db.t3.micro",
    "db.t3.small",
    "db.t3.medium",
    "db.t4g.micro",
    "db.t4g.small",
    "db.t4g.medium",
    "db.m5.large",
    "db.m6g.large",
    "db.m6i.large",
    "db.r5.large",
    "db.r6g.large",
    "db.r6i.large",
];

/// What an operation that succeeded is reported as: the source type, its categories and the
/// message.
fn event_of(op: &str) -> Option<(&'static str, &'static str, &'static str)> {
    const CHANGE: &str = "configuration change";
    Some(match op {
        "CreateDBInstance" | "CreateDBInstanceReadReplica" => {
            ("db-instance", "creation", "DB instance created")
        }
        "RestoreDBInstanceFromDBSnapshot" => (
            "db-instance",
            "creation",
            "DB instance restored from snapshot",
        ),
        "ModifyDBInstance" => ("db-instance", CHANGE, "DB instance modified"),
        "RebootDBInstance" => ("db-instance", "availability", "DB instance restarted"),
        "StartDBInstance" => ("db-instance", "notification", "DB instance started"),
        "StopDBInstance" => ("db-instance", "notification", "DB instance stopped"),
        "PromoteReadReplica" => ("db-instance", CHANGE, "Read replica promoted"),
        "DeleteDBInstance" => ("db-instance", "deletion", "DB instance deleted"),
        "CreateDBCluster" => ("db-cluster", "creation", "DB cluster created"),
        "RestoreDBClusterFromSnapshot" => (
            "db-cluster",
            "creation",
            "DB cluster restored from snapshot",
        ),
        "ModifyDBCluster" => ("db-cluster", CHANGE, "DB cluster modified"),
        "RebootDBCluster" => ("db-cluster", "notification", "DB cluster restarted"),
        "StartDBCluster" => ("db-cluster", "notification", "DB cluster started"),
        "StopDBCluster" => ("db-cluster", "notification", "DB cluster stopped"),
        "FailoverDBCluster" => ("db-cluster", "failover", "DB cluster failed over"),
        "DeleteDBCluster" => ("db-cluster", "deletion", "DB cluster deleted"),
        "CreateDBSnapshot" | "CopyDBSnapshot" => {
            ("db-snapshot", "creation", "Manual snapshot created")
        }
        "DeleteDBSnapshot" => ("db-snapshot", "deletion", "Manual snapshot deleted"),
        "CreateDBClusterSnapshot" | "CopyDBClusterSnapshot" => (
            "db-cluster-snapshot",
            "backup",
            "Manual cluster snapshot created",
        ),
        "ModifyDBParameterGroup" | "ResetDBParameterGroup" => {
            ("db-parameter-group", CHANGE, "DB parameter group updated")
        }
        _ => return None,
    })
}

/// The member of a result, and the member of that, which name the event's source.
fn source_of(source_type: &str) -> (&'static str, &'static str) {
    match source_type {
        "db-instance" => ("DBInstance", "DBInstanceIdentifier"),
        "db-cluster" => ("DBCluster", "DBClusterIdentifier"),
        "db-snapshot" => ("DBSnapshot", "DBSnapshotIdentifier"),
        "db-cluster-snapshot" => ("DBClusterSnapshot", "DBClusterSnapshotIdentifier"),
        _ => ("", "DBParameterGroupName"),
    }
}

/// A page of `items` under `field`: `MaxRecords` from 20 to `most`, from `Marker`.
pub(crate) fn page(
    items: Vec<Value>,
    field: &str,
    b: &Value,
    most: i64,
) -> Result<Value, CloudError> {
    let max = int_of(b, "MaxRecords").unwrap_or(100);
    if !(20..=most).contains(&max) {
        return Err(invalid(format!(
            "MaxRecords must be between 20 and {most}."
        )));
    }
    let start = match opt_str(b, "Marker") {
        Some(m) => m.parse().map_err(|_| invalid("Invalid Marker."))?,
        None => 0usize,
    };
    let max = max as usize;
    let mut out = json!({ field: items.iter().skip(start).take(max).collect::<Vec<_>>() });
    if start + max < items.len() {
        out["Marker"] = json!((start + max).to_string());
    }
    Ok(out)
}

impl Rds {
    pub(crate) fn note(&self, ctx: &RequestContext, op: &str, result: &Value) {
        let Some((source_type, category, message)) = event_of(op) else {
            return;
        };
        let (wrap, field) = source_of(source_type);
        let source = if wrap.is_empty() {
            &result[field]
        } else {
            &result[wrap][field]
        };
        let Some(source) = source.as_str() else {
            return;
        };
        let segment = match source_type {
            "db-instance" => INSTANCE.arn_segment,
            "db-cluster" => CLUSTER.arn_segment,
            "db-snapshot" => SNAPSHOT.arn_segment,
            "db-cluster-snapshot" => CLUSTER_SNAPSHOT.arn_segment,
            _ => PARAMETER_GROUP.arn_segment,
        };
        self.prune_events(ctx);
        let (account, region) = account_region(ctx);
        let name = self.host.ids.uuid().to_string();
        let body = json!({
            "SourceIdentifier": source, "SourceType": source_type, "Message": message,
            "EventCategories": [category], "Date": self.now(),
            "SourceArn": format!("arn:aws:rds:{region}:{account}:{segment}:{source}"),
        });
        self.notify(ctx, &body);
        let target = CrudTarget {
            id: Self::key(ctx, &name),
            name,
            parent: parent(ctx),
        };
        if let Err(e) = self.engine.create(&ctx.sandbox, EVENT, &target, body) {
            tracing::warn!("RDS event not recorded: {e}");
        }
    }

    /// Drops the events older than AWS keeps them.
    fn prune_events(&self, ctx: &RequestContext) {
        let oldest = self.host.clock.now() - time::Duration::minutes(RETENTION);
        for r in self.engine.list(&ctx.sandbox, EVENT, &parent(ctx)) {
            let at = OffsetDateTime::parse(str_of(&r.body, "Date"), &Rfc3339);
            if at.is_ok_and(|at| at < oldest) {
                self.engine.delete(&ctx.sandbox, EVENT, &r.id);
            }
        }
    }

    pub(crate) fn describe_events(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let source = opt_str(b, "SourceIdentifier").map(str::to_ascii_lowercase);
        let source_type = opt_str(b, "SourceType");
        if source.is_some() && source_type.is_none() {
            return Err(invalid(
                "SourceType is required when SourceIdentifier is specified.",
            ));
        }
        let time = |key: &str| {
            opt_str(b, key)
                .map(|t| {
                    OffsetDateTime::parse(t, &Rfc3339)
                        .map_err(|_| invalid(format!("{key} is not a valid time.")))
                })
                .transpose()
        };
        self.prune_events(ctx);
        let now: OffsetDateTime = self.host.clock.now();
        let end = time("EndTime")?.unwrap_or(now);
        let minutes = int_of(b, "Duration").unwrap_or(60).clamp(0, RETENTION);
        let oldest = now - time::Duration::minutes(RETENTION);
        let start = time("StartTime")?
            .unwrap_or(end - time::Duration::minutes(minutes))
            .max(oldest);
        let categories = strings(b.get("EventCategories"));
        let mut events: Vec<(OffsetDateTime, Value)> = self
            .engine
            .list(&ctx.sandbox, EVENT, &parent(ctx))
            .into_iter()
            .filter_map(|r| {
                let at = OffsetDateTime::parse(str_of(&r.body, "Date"), &Rfc3339).ok()?;
                Some((at, r.body))
            })
            .filter(|(at, e)| {
                (start..=end).contains(at)
                    && source_type.is_none_or(|t| e["SourceType"] == t)
                    && source.as_deref().is_none_or(|s| e["SourceIdentifier"] == s)
                    && (categories.is_empty()
                        || strings(e.get("EventCategories"))
                            .iter()
                            .any(|c| categories.contains(c)))
            })
            .collect();
        events.sort_by_key(|(at, _)| *at);
        page(
            events.into_iter().map(|(_, e)| e).collect(),
            "Events",
            b,
            100,
        )
    }

    pub(crate) fn orderable_options(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let engine = opt_str(b, "Engine")
            .ok_or_else(|| fault("MissingParameter", 400, "Engine is required."))?;
        let (_, region) = account_region(ctx);
        let zones: Vec<Value> = ["a", "b", "c"]
            .iter()
            .map(|z| json!({"Name": format!("{region}{z}")}))
            .collect();
        let aurora = engine.starts_with("aurora");
        let classes = match engine {
            e if e.starts_with("aurora") => AURORA_CLASSES,
            "sqlserver-ex" => &CLASSES[..3],
            "sqlserver-se" => &CLASSES[6..],
            "docdb" | "neptune" => family::CLASSES,
            _ => CLASSES,
        };
        let versions = Self::engine_versions(&json!({
            "Engine": engine, "EngineVersion": b["EngineVersion"],
        }));
        let mut out = Vec::new();
        for v in versions["DBEngineVersions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let version = str_of(v, "EngineVersion");
            let license = engine_info(engine, Some(version)).license;
            if opt_str(b, "LicenseModel").is_some_and(|l| l != license) {
                continue;
            }
            for class in classes {
                if opt_str(b, "DBInstanceClass").is_some_and(|c| c != *class) {
                    continue;
                }
                out.push(json!({
                    "Engine": engine, "EngineVersion": version, "DBInstanceClass": class,
                    "LicenseModel": license, "AvailabilityZones": zones,
                    "MultiAZCapable": engine != "sqlserver-ex",
                    "ReadReplicaCapable": !engine.starts_with("sqlserver"), "Vpc": true,
                    "SupportsStorageEncryption": true,
                    "StorageType": match engine {
                        "docdb" | "neptune" => "standard",
                        _ if aurora => "aurora",
                        _ => "gp2",
                    },
                    "SupportsIops": false, "SupportsEnhancedMonitoring": true,
                    "SupportsIAMDatabaseAuthentication": !engine.starts_with("sqlserver"),
                    "SupportsPerformanceInsights": true,
                    "SupportedEngineModes": ["provisioned"],
                    "SupportedNetworkTypes": ["IPV4"],
                }));
            }
        }
        page(out, "OrderableDBInstanceOptions", b, 10_000)
    }

    /// A snapshot named by identifier or by its ARN in this account and region.
    fn source_snapshot(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        reference: &str,
    ) -> Result<Value, CloudError> {
        if !reference.starts_with("arn:") {
            return Ok(self.find(ctx, kind, reference)?.body);
        }
        self.all(ctx, kind)
            .into_iter()
            .find(|r| r.body[kind.arn_field] == reference)
            .map(|r| r.body)
            .ok_or_else(|| {
                fault(
                    kind.not_found,
                    404,
                    format!("Snapshot {reference} not found in this account and region."),
                )
            })
    }

    pub(crate) fn copy_snapshot(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let cluster = op.contains("DBCluster");
        let (kind, wrap) = if cluster {
            (CLUSTER_SNAPSHOT, "DBClusterSnapshot")
        } else {
            (SNAPSHOT, "DBSnapshot")
        };
        let source_field = format!("Source{}", kind.id_field);
        let target_field = format!("Target{}", kind.id_field);
        let source = self.source_snapshot(ctx, kind, str_of(b, &source_field))?;
        let mut body = source.clone();
        body["SnapshotType"] = json!("manual");
        body["SnapshotCreateTime"] = json!(self.now());
        let arn_field = if cluster {
            "SourceDBClusterSnapshotArn".to_string()
        } else {
            source_field
        };
        body[arn_field] = source[kind.arn_field].clone();
        copy(&mut body, b, &["KmsKeyId", "OptionGroupName"]);
        let mut tags = b.clone();
        if bool_of(b, "CopyTags") == Some(true) && items(b.get("Tags")).is_empty() {
            tags["Tags"] = source["TagList"].clone();
        }
        let copied = self.insert(ctx, kind, str_of(b, &target_field), body, &tags)?;
        Ok(json!({ wrap: copied }))
    }

    pub(crate) fn copy_parameter_group(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (kind, stem, wrap) = if op.contains("DBCluster") {
            (
                CLUSTER_PARAMETER_GROUP,
                "DBClusterParameterGroup",
                "DBClusterParameterGroup",
            )
        } else {
            (PARAMETER_GROUP, "DBParameterGroup", "DBParameterGroup")
        };
        let from = str_of(b, &format!("Source{stem}Identifier"));
        let from = from.rsplit(':').next().unwrap_or(from);
        let (family, parameters) = match from.strip_prefix("default.") {
            Some(family) if self.get(ctx, kind, from).is_none() => (json!(family), json!({})),
            _ => {
                let mut r = self.find(ctx, kind, from)?.body;
                (r["DBParameterGroupFamily"].take(), r["_parameters"].take())
            }
        };
        let body = json!({
            "DBParameterGroupFamily": family,
            "Description": b[format!("Target{stem}Description")],
            "_parameters": parameters,
        });
        let name = str_of(b, &format!("Target{stem}Identifier"));
        Ok(json!({ wrap: self.insert(ctx, kind, name, body, b)? }))
    }

    pub(crate) fn reboot_cluster(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let rec = self.find(ctx, CLUSTER, str_of(b, "DBClusterIdentifier"))?;
        if rec.body["Status"] != "available" {
            return Err(fault(
                "InvalidDBClusterStateFault",
                400,
                "The DB cluster must be available to reboot.",
            ));
        }
        Ok(json!({ "DBCluster": public(rec.body) }))
    }

    /// A replica becomes a standalone instance.
    pub(crate) fn promote(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.find(ctx, INSTANCE, str_of(b, "DBInstanceIdentifier"))?;
        let refuse = |msg: &str| Err(fault("InvalidDBInstanceState", 400, msg));
        let mut body = rec.body.clone();
        let Some(source) =
            opt_str(&body, "ReadReplicaSourceDBInstanceIdentifier").map(str::to_string)
        else {
            return refuse("DB Instance is not a read replica.");
        };
        if body.get("_local").is_some() {
            return refuse(
                "MCLE cannot promote a replica that shares its source's running database.",
            );
        }
        if let Some(o) = body.as_object_mut() {
            o.remove("ReadReplicaSourceDBInstanceIdentifier");
        }
        body["BackupRetentionPeriod"] = json!(int_of(b, "BackupRetentionPeriod").unwrap_or(1));
        copy(&mut body, b, &["PreferredBackupWindow"]);
        let replica = str_of(&body, "DBInstanceIdentifier").to_string();
        self.set_replicas(ctx, &source, None, Some(&replica))?;
        Ok(json!({ "DBInstance": self.update(ctx, rec, body)? }))
    }

    /// The engine of the snapshot a restore starts from.
    pub(crate) fn restored_engine(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if op.contains("DBCluster") {
            let from = str_of(b, "SnapshotIdentifier");
            self.source_snapshot(ctx, CLUSTER_SNAPSHOT, from)
        } else {
            let from = str_of(b, "DBSnapshotIdentifier");
            self.source_snapshot(ctx, SNAPSHOT, from)
        }
    }

    /// The new resource is what creating it with the snapshot's settings, overridden by the
    /// request, would make. No data is restored.
    pub(crate) fn restore(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let cluster = op.contains("DBCluster");
        let snapshot = self.restored_engine(ctx, op, b)?;
        let engine = str_of(&snapshot, "Engine");
        let family = |e: &str| e.split('-').next().unwrap_or_default().to_string();
        if opt_str(b, "Engine").is_some_and(|e| family(e) != family(engine)) {
            return Err(combination(format!("The snapshot's engine is {engine}.")));
        }
        let mut input = json!({
            "Engine": engine,
            "EngineVersion": snapshot["EngineVersion"],
            "MasterUsername": snapshot["MasterUsername"],
            "Port": snapshot["Port"],
            "StorageEncrypted": snapshot[if cluster { "StorageEncrypted" } else { "Encrypted" }],
            "StorageType": snapshot["StorageType"],
            "AllocatedStorage": snapshot["AllocatedStorage"],
            "DBInstanceClass": snapshot["_class"],
            "DBName": snapshot["_database"],
            "DatabaseName": snapshot["_database"],
        });
        if let (Some(into), Some(given)) = (input.as_object_mut(), b.as_object()) {
            into.retain(|_, v| !v.is_null());
            into.extend(
                given
                    .iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), v.clone())),
            );
        }
        // A Neptune snapshot names a user its clusters cannot be created with.
        if engine == "neptune" {
            input["MasterUsername"] = Value::Null;
        }
        if cluster {
            self.cluster(ctx, "CreateDBCluster", &input, None)
        } else {
            self.instance(ctx, "CreateDBInstance", &input, None)
        }
    }
}
