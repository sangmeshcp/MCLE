#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod attr;
mod backups;
mod expr;
mod extras;
mod items;
mod partiql;
mod replicas;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_kvdoc::KvdocEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Table records are generic CRUD; items live in the kvdoc engine, one container per table.
pub struct DynamoDb {
    generic: GenericCrudFacade,
    items: KvdocEngine,
    host: Host,
    /// Held while a table's settings are read, changed and written back.
    tables: std::sync::Mutex<()>,
    /// Held while changes are sent to Kinesis, so that they arrive in order.
    delivering: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(DynamoDb {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        items: KvdocEngine::new(host),
        host: host.clone(),
        tables: Default::default(),
        delivering: Default::default(),
    })
}

pub(crate) fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "ValidationException", msg)
}

pub(crate) fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// A secondary index.
#[derive(Clone, Debug)]
pub(crate) struct Index {
    pub name: String,
    pub pk: String,
    pub sk: Option<String>,
    /// `ALL`, `KEYS_ONLY` or `INCLUDE`.
    pub projection: String,
    pub include: Vec<String>,
}

/// What item operations need from a table record.
#[derive(Clone, Debug)]
pub(crate) struct Table {
    pub name: String,
    pub container: String,
    pub arn: String,
    pub pk: String,
    pub sk: Option<String>,
    pub indexes: Vec<Index>,
    pub ttl: Option<String>,
    pub stream: Option<String>,
    pub record: CrudRecord,
}

fn key_schema(ks: &Value) -> (Option<String>, Option<String>) {
    let find = |t: &str| {
        ks.as_array()?
            .iter()
            .find(|k| k["KeyType"] == t)
            .and_then(|k| k["AttributeName"].as_str())
            .map(str::to_string)
    };
    (find("HASH"), find("RANGE"))
}

fn indexes(body: &Value, field: &str, base_pk: &str) -> Vec<Index> {
    body[field]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|i| i["IndexStatus"] != "DELETING")
                .filter_map(|i| {
                    let (pk, sk) = key_schema(&i["KeySchema"]);
                    Some(Index {
                        name: i["IndexName"].as_str()?.to_string(),
                        pk: pk.unwrap_or_else(|| base_pk.to_string()),
                        sk,
                        projection: i["Projection"]["ProjectionType"]
                            .as_str()
                            .unwrap_or("ALL")
                            .to_string(),
                        include: i["Projection"]["NonKeyAttributes"]
                            .as_array()
                            .map(|n| {
                                n.iter()
                                    .filter_map(|x| x.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Table {
    pub fn from_record(record: CrudRecord) -> Table {
        let b = &record.body;
        let (pk, sk) = key_schema(&b["KeySchema"]);
        let pk = pk.unwrap_or_default();
        let mut ix = indexes(b, "GlobalSecondaryIndexes", &pk);
        ix.extend(indexes(b, "LocalSecondaryIndexes", &pk));
        let stream = (b["StreamSpecification"]["StreamEnabled"] == true)
            .then(|| {
                b["StreamSpecification"]["StreamViewType"]
                    .as_str()
                    .map(str::to_string)
            })
            .flatten();
        Table {
            name: b["TableName"].as_str().unwrap_or_default().to_string(),
            container: record.id.clone(),
            arn: b["TableArn"].as_str().unwrap_or_default().to_string(),
            pk,
            sk,
            indexes: ix,
            ttl: (b["TimeToLiveDescription"]["TimeToLiveStatus"] == "ENABLED")
                .then(|| {
                    b["TimeToLiveDescription"]["AttributeName"]
                        .as_str()
                        .map(str::to_string)
                })
                .flatten(),
            stream,
            record,
        }
    }

    pub fn index(&self, name: &str) -> Result<&Index, CloudError> {
        self.indexes.iter().find(|i| i.name == name).ok_or_else(|| {
            invalid(format!(
                "The table does not have the specified index: {name}"
            ))
        })
    }

    pub fn key_names(&self) -> Vec<&str> {
        std::iter::once(self.pk.as_str())
            .chain(self.sk.as_deref())
            .collect()
    }
}

impl DynamoDb {
    pub(crate) fn table_id(ctx: &RequestContext, name: &str) -> String {
        if name.starts_with("arn:") {
            let mut parts = name.splitn(6, ':');
            let (_, _, _, region, account, rest) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
            );
            let table = rest.strip_prefix("table/").unwrap_or(rest);
            let table = table.split('/').next().unwrap_or(table);
            return format!("{account}/{region}/{table}");
        }
        let (account, region) = scope(ctx);
        format!("{account}/{region}/{name}")
    }

    pub(crate) fn table(&self, ctx: &RequestContext, name: &str) -> Result<Table, CloudError> {
        if name.is_empty() {
            return Err(invalid("1 validation error detected: Value null at 'tableName' failed to satisfy constraint: Member must not be null"));
        }
        // IAM judges the ARN as sent, so it has to name the table and nothing below it.
        let below = name.starts_with("arn:")
            && name
                .split_once(":table/")
                .is_none_or(|(_, table)| table.contains('/'));
        if below {
            return Err(invalid("Invalid table ARN"));
        }
        let rec = self
            .generic
            .engine()
            .get(&ctx.sandbox, "table", &Self::table_id(ctx, name))
            .ok_or_else(|| {
                err(
                    ErrorKind::NotFound,
                    "ResourceNotFoundException",
                    "Requested resource not found",
                )
            })?;
        let t = Table::from_record(rec);
        self.expire(ctx, &t);
        Ok(t)
    }

    /// A stream label: the time the stream was enabled, as DynamoDB writes it.
    fn stream_label(&self) -> String {
        let t = self.host.clock.now();
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second(),
            t.millisecond()
        )
    }

    pub(crate) fn save(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        self.generic.engine().replace(&ctx.sandbox, rec, body)
    }

    /// Fills in what a table description computes: item counts, index status and stream
    /// labels.
    fn describe(&self, ctx: &RequestContext, body: &Value) -> Value {
        let mut b = body.clone();
        let Some(rec) = b["TableName"].as_str().and_then(|n| {
            self.generic
                .engine()
                .get(&ctx.sandbox, "table", &Self::table_id(ctx, n))
        }) else {
            return b;
        };
        let t = Table::from_record(rec);
        if let Some(o) = b.as_object_mut() {
            o.retain(|k, _| !k.starts_with('_'));
        }
        let (count, bytes) = self.items.stats(&ctx.sandbox, &t.container);
        b["ItemCount"] = json!(count);
        b["TableSizeBytes"] = json!(bytes);
        let on_demand = b["BillingModeSummary"]["BillingMode"] == "PAY_PER_REQUEST"
            || b["BillingMode"] == "PAY_PER_REQUEST";
        fill_warm_throughput(&mut b, on_demand);
        for field in ["GlobalSecondaryIndexes", "LocalSecondaryIndexes"] {
            if let Some(a) = b[field].as_array_mut() {
                for i in a.iter_mut() {
                    let name = i["IndexName"].as_str().unwrap_or_default().to_string();
                    let n = self
                        .items
                        .scan(&ctx.sandbox, &t.container, Some(&name))
                        .len();
                    i["IndexArn"] = json!(format!("{}/index/{name}", t.arn));
                    i["ItemCount"] = json!(n);
                    i["IndexSizeBytes"] = json!(0);
                    if field == "GlobalSecondaryIndexes" {
                        if i.get("IndexStatus").is_none() {
                            i["IndexStatus"] = json!("ACTIVE");
                        }
                        if i.get("ProvisionedThroughput").is_none() {
                            i["ProvisionedThroughput"] = json!({"ReadCapacityUnits": 0, "WriteCapacityUnits": 0, "NumberOfDecreasesToday": 0});
                        }
                        fill_warm_throughput(i, on_demand);
                    }
                }
            }
        }
        if !replicas::regions(&t.record.body).is_empty() {
            b["Replicas"] = json!(self.replica_descriptions(ctx, &t.record.id, &t.record.body));
        }
        b
    }

    /// Turns on a stream of the kvdoc container and records its ARN and label in `body`.
    pub(crate) fn start_stream(
        &self,
        ctx: &RequestContext,
        container: &str,
        arn: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        // Off and on again, so that the stream starts here even if changes were already
        // captured for a Kinesis destination.
        self.items
            .set_stream(&ctx.sandbox, container, false)
            .map_err(|e| invalid(e.message))?;
        let first = self
            .items
            .set_stream(&ctx.sandbox, container, true)
            .map_err(|e| invalid(e.message))?;
        body["_StreamStart"] = json!(first - 1);
        if let Some(o) = body.as_object_mut() {
            o.remove("_StreamEnd");
        }
        let label = self.stream_label();
        body["LatestStreamArn"] = json!(format!("{arn}/stream/{label}"));
        body["LatestStreamLabel"] = json!(label);
        Ok(())
    }

    fn update_table(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let _tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let name = body["TableName"].as_str().unwrap_or_default();
        if body["MultiRegionConsistency"] == "STRONG" {
            return Err(CloudError::new(
                ErrorKind::NotImplemented,
                "MCLE: global tables with multi-Region strong consistency are not supported.",
            ));
        }
        if let Some(updates) = body["ReplicaUpdates"].as_array() {
            if Self::old_global(&self.table(ctx, name)?.record.body) {
                return Err(invalid(
                    "This table belongs to a 2017.11.29 global table; use UpdateGlobalTable",
                ));
            }
            // One kind of change per call; refused before anything is applied.
            const OTHERS: &[&str] = &[
                "AttributeDefinitions",
                "BillingMode",
                "DeletionProtectionEnabled",
                "TableClass",
                "ProvisionedThroughput",
                "OnDemandThroughput",
                "WarmThroughput",
                "StreamSpecification",
                "GlobalSecondaryIndexUpdates",
            ];
            if let Some(other) = OTHERS.iter().find(|k| body.get(**k).is_some()) {
                return Err(invalid(format!(
                    "ReplicaUpdates cannot be requested together with {other}"
                )));
            }
            self.check_replicas(ctx, name, updates)?;
            self.update_replicas(ctx, name, updates)?;
        }
        let t = self.table(ctx, name)?;
        let mut b = t.record.body.clone();
        if let Some(defs) = body["AttributeDefinitions"].as_array() {
            let mut all: Vec<Value> = b["AttributeDefinitions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for d in defs {
                if !all.iter().any(|x| x["AttributeName"] == d["AttributeName"]) {
                    all.push(d.clone());
                }
            }
            b["AttributeDefinitions"] = json!(all);
        }
        for k in [
            "BillingMode",
            "DeletionProtectionEnabled",
            "TableClass",
            "ProvisionedThroughput",
            "OnDemandThroughput",
            "WarmThroughput",
        ] {
            if let Some(v) = body.get(k) {
                b[k] = v.clone();
            }
        }
        if let Some(m) = body["BillingMode"].as_str() {
            b["BillingModeSummary"] = json!({"BillingMode": m});
        }
        if let Some(c) = body["TableClass"].as_str() {
            b["TableClassSummary"] = json!({"TableClass": c});
        }
        if let Some(spec) = body.get("StreamSpecification") {
            let on = spec["StreamEnabled"] == true;
            if on && t.stream.is_some() {
                return Err(invalid(format!(
                    "Table already has an enabled stream: {}",
                    b["LatestStreamArn"].as_str().unwrap_or_default()
                )));
            }
            if !on && t.stream.is_none() {
                return Err(invalid("Table already has stream disabled"));
            }
            if !on && !replicas::regions(&b).is_empty() {
                return Err(invalid(
                    "The stream of a global table replica cannot be disabled",
                ));
            }
            if on {
                self.start_stream(ctx, &t.container, &t.arn, &mut b)?;
            } else {
                b["_StreamEnd"] = json!(self
                    .items
                    .stream_bounds(&ctx.sandbox, &t.container)
                    .map_or(0, |(_, last)| last));
                if !self.streams_out(&ctx.sandbox, &t.container) {
                    self.items
                        .set_stream(&ctx.sandbox, &t.container, false)
                        .map_err(|e| invalid(e.message))?;
                }
            }
            b["StreamSpecification"] = spec.clone();
        }
        if let Some(updates) = body["GlobalSecondaryIndexUpdates"].as_array() {
            let mut gsis: Vec<Value> = b["GlobalSecondaryIndexes"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for u in updates {
                if let Some(c) = u.get("Create") {
                    let name = c["IndexName"].as_str().unwrap_or_default();
                    if gsis.iter().any(|g| g["IndexName"] == name) {
                        return Err(invalid(format!(
                            "Attempting to create an index which already exists: {name}"
                        )));
                    }
                    let mut g = c.clone();
                    g["IndexStatus"] = json!("ACTIVE");
                    g["Backfilling"] = json!(false);
                    gsis.push(g);
                } else if let Some(d) = u.get("Delete") {
                    let name = d["IndexName"].as_str().unwrap_or_default();
                    let before = gsis.len();
                    gsis.retain(|g| g["IndexName"] != name);
                    if gsis.len() == before {
                        return Err(err(
                            ErrorKind::NotFound,
                            "ResourceNotFoundException",
                            format!("Requested resource not found: Index: {name}"),
                        ));
                    }
                } else if let Some(up) = u.get("Update") {
                    let name = up["IndexName"].as_str().unwrap_or_default();
                    if let Some(g) = gsis.iter_mut().find(|g| g["IndexName"] == name) {
                        for (k, v) in up.as_object().into_iter().flatten() {
                            g[k] = v.clone();
                        }
                    }
                }
            }
            b["GlobalSecondaryIndexes"] = json!(gsis);
        }
        let rec = self.save(ctx, t.record.clone(), b)?;
        let t2 = Table::from_record(rec.clone());
        if body.get("GlobalSecondaryIndexUpdates").is_some() {
            self.reindex(ctx, &t2)?;
        }
        if body.get("ReplicaUpdates").is_none() {
            self.share_settings(ctx, &rec)?;
        }
        Ok(json!({"TableDescription": self.describe(ctx, &rec.body)}))
    }

    fn time_to_live(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let _tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let t = self.table(ctx, body["TableName"].as_str().unwrap_or_default())?;
        if op == "DescribeTimeToLive" {
            let d = t
                .record
                .body
                .get("TimeToLiveDescription")
                .cloned()
                .unwrap_or(json!({"TimeToLiveStatus": "DISABLED"}));
            return Ok(json!({"TimeToLiveDescription": d}));
        }
        let spec = &body["TimeToLiveSpecification"];
        let name = spec["AttributeName"].as_str().unwrap_or_default();
        let on = spec["Enabled"] == true;
        if on && t.ttl.is_some() {
            return Err(invalid("TimeToLive is already enabled"));
        }
        if !on && t.ttl.is_none() {
            return Err(invalid("TimeToLive is already disabled"));
        }
        let mut b = t.record.body.clone();
        b["TimeToLiveDescription"] = if on {
            json!({"TimeToLiveStatus": "ENABLED", "AttributeName": name})
        } else {
            json!({"TimeToLiveStatus": "DISABLED"})
        };
        let rec = self.save(ctx, t.record, b)?;
        self.reindex(ctx, &Table::from_record(rec.clone()))?;
        self.share_settings(ctx, &rec)?;
        Ok(json!({"TimeToLiveSpecification": spec}))
    }

    fn continuous_backups(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let _tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let name = body["TableName"].as_str().unwrap_or_default();
        let t = self.table(ctx, name).map_err(|e| match e.kind {
            mcle_sdk::error::ErrorKind::NotFound => {
                CloudError::not_found(format!("Table not found: {name}"))
                    .with_code("TableNotFoundException")
            }
            _ => e,
        })?;
        let describe = |pitr: &Value| {
            let on = pitr["PointInTimeRecoveryEnabled"] == true;
            let mut d =
                json!({"PointInTimeRecoveryStatus": if on { "ENABLED" } else { "DISABLED" }});
            if on {
                d["RecoveryPeriodInDays"] = pitr["RecoveryPeriodInDays"].clone();
                d["EarliestRestorableDateTime"] = pitr["EarliestRestorableDateTime"].clone();
                d["LatestRestorableDateTime"] = pitr["LatestRestorableDateTime"].clone();
            }
            json!({"ContinuousBackupsDescription": {
                "ContinuousBackupsStatus": "ENABLED",
                "PointInTimeRecoveryDescription": d,
            }})
        };
        if op == "DescribeContinuousBackups" {
            return Ok(describe(&t.record.body["_Pitr"]));
        }
        let spec = &body["PointInTimeRecoverySpecification"];
        let Some(on) = spec["PointInTimeRecoveryEnabled"].as_bool() else {
            return Err(invalid("1 validation error detected: Value null at 'pointInTimeRecoverySpecification' failed to satisfy constraint: Member must not be null"));
        };
        let days = spec["RecoveryPeriodInDays"].as_u64().unwrap_or(35);
        if !(1..=35).contains(&days) {
            return Err(invalid("RecoveryPeriodInDays must be between 1 and 35."));
        }
        let now = self.host.clock.now().unix_timestamp();
        let pitr = if on {
            json!({"PointInTimeRecoveryEnabled": true, "RecoveryPeriodInDays": days,
                   "EarliestRestorableDateTime": now, "LatestRestorableDateTime": now})
        } else {
            json!({"PointInTimeRecoveryEnabled": false})
        };
        let mut b = t.record.body.clone();
        b["_Pitr"] = pitr.clone();
        self.save(ctx, t.record, b)?;
        Ok(describe(&pitr))
    }

    fn create_check(&self, body: &Value) -> Result<(), CloudError> {
        let defs: Vec<&str> = body["AttributeDefinitions"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|d| d["AttributeName"].as_str())
                    .collect()
            })
            .unwrap_or_default();
        let (pk, sk) = key_schema(&body["KeySchema"]);
        let pk = pk.ok_or_else(|| invalid("1 validation error detected: Value null at 'keySchema' failed to satisfy constraint: Member must not be null"))?;
        let mut used = vec![pk.clone()];
        used.extend(sk);
        for field in ["GlobalSecondaryIndexes", "LocalSecondaryIndexes"] {
            for i in body[field].as_array().into_iter().flatten() {
                let (p, s) = key_schema(&i["KeySchema"]);
                used.extend(p);
                used.extend(s);
            }
        }
        for u in &used {
            if !defs.contains(&u.as_str()) {
                return Err(invalid(format!("One or more parameter values were invalid: Some index key attributes are not defined in AttributeDefinitions. Keys: [{u}], AttributeDefinitions: [{}]", defs.join(", "))));
            }
        }
        for d in &defs {
            if !used.iter().any(|u| u == d) {
                return Err(invalid("One or more parameter values were invalid: Number of attributes in KeySchema does not exactly match number of attributes defined in AttributeDefinitions"));
            }
        }
        Ok(())
    }

    fn after_create(&self, ctx: &RequestContext, out: &mut OpOutput) -> Result<(), CloudError> {
        let mcle_sdk::io::Body::Json(v) = &mut out.body else {
            return Ok(());
        };
        let name = v["TableDescription"]["TableName"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let t = self.table(ctx, &name)?;
        let mut b = t.record.body.clone();
        if let Some(a) = b["GlobalSecondaryIndexes"].as_array_mut() {
            for g in a {
                g["IndexStatus"] = json!("ACTIVE");
            }
        }
        if b["StreamSpecification"]["StreamEnabled"] == true {
            self.start_stream(ctx, &t.container, &t.arn, &mut b)?;
        }
        let rec = self.save(ctx, t.record, b)?;
        v["TableDescription"] = self.describe(ctx, &rec.body);
        Ok(())
    }
}

/// What a table or index can serve at once: as asked for, but never less than its provisioned
/// capacity or, on demand, than what every new table starts with.
fn fill_warm_throughput(v: &mut Value, on_demand: bool) {
    let mut warm = json!({"Status": "ACTIVE"});
    for (unit, capacity, least) in [
        ("ReadUnitsPerSecond", "ReadCapacityUnits", 12_000),
        ("WriteUnitsPerSecond", "WriteCapacityUnits", 4_000),
    ] {
        let floor = match on_demand {
            true => least,
            false => v["ProvisionedThroughput"][capacity].as_i64().unwrap_or(0),
        };
        let asked = v["WarmThroughput"][unit].as_i64().unwrap_or(0);
        warm[unit] = json!(asked.max(floor));
    }
    v["WarmThroughput"] = warm;
}

#[async_trait::async_trait]
impl ServiceFacade for DynamoDb {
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
        let out = self.serve_op(ctx, op, input).await;
        self.deliver_changes(&ctx.sandbox).await;
        out
    }
}

impl DynamoDb {
    async fn serve_op(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let body = input.body.clone();
        match meta.name {
            n if n.ends_with("KinesisStreamingDestination") => {
                return Ok(OpOutput::json(self.kinesis_op(ctx, n, &body).await?))
            }
            n if n.contains("GlobalTable") => {
                return Ok(OpOutput::json(self.global_table_op(ctx, n, &body)?))
            }
            n @ ("DescribeLimits" | "DescribeEndpoints") => {
                return Ok(OpOutput::json(self.account_op(ctx, n, &body)?))
            }
            n if n.ends_with("ContributorInsights") => {
                return Ok(OpOutput::json(self.account_op(ctx, n, &body)?))
            }
            "UpdateTable" => return Ok(OpOutput::json(self.update_table(ctx, &body)?)),
            "UpdateTimeToLive" | "DescribeTimeToLive" => {
                return Ok(OpOutput::json(self.time_to_live(ctx, meta.name, &body)?))
            }
            "DescribeContinuousBackups" | "UpdateContinuousBackups" => {
                return Ok(OpOutput::json(
                    self.continuous_backups(ctx, meta.name, &body)?,
                ))
            }
            "CreateBackup"
            | "DescribeBackup"
            | "DeleteBackup"
            | "ListBackups"
            | "RestoreTableFromBackup"
            | "RestoreTableToPointInTime" => {
                return Ok(OpOutput::json(self.backup_op(ctx, meta.name, &body).await?))
            }
            "PutResourcePolicy" | "GetResourcePolicy" | "DeleteResourcePolicy" => {
                return Ok(OpOutput::json(self.resource_policy(ctx, meta.name, &body)?))
            }
            "ExecuteStatement" | "BatchExecuteStatement" | "ExecuteTransaction" => {
                return Ok(OpOutput::json(self.partiql(ctx, meta.name, &body)?))
            }
            _ => {}
        }
        if meta.crud.is_none() {
            return Ok(OpOutput::json(self.items_op(ctx, meta.name, &body)?));
        }
        // Tags and settings of a table are changed through both paths below.
        let _tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let table = body["TableName"].as_str().unwrap_or_default().to_string();
        let mut group = Vec::new();
        if meta.name == "CreateTable" {
            self.create_check(&body)?;
            if body["ResourcePolicy"]
                .as_str()
                .is_some_and(|p| !backups::valid_policy(p))
            {
                return Err(invalid("Invalid resource-based policy"));
            }
        }
        if meta.name == "DeleteTable" {
            let t = self.table(ctx, &table)?;
            if t.record.body["DeletionProtectionEnabled"] == true {
                return Err(invalid("Resource cannot be deleted as it is currently protected against deletion. Disable deletion protection first."));
            }
            group = replicas::regions(&t.record.body);
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match meta.name {
            "CreateTable" => {
                self.after_create(ctx, &mut out)?;
                if body["ResourcePolicy"].is_string() {
                    let t = self.table(ctx, &table)?;
                    let mut record = t.record.body.clone();
                    record["_ResourcePolicy"] = body["ResourcePolicy"].clone();
                    record["_PolicyRevision"] = json!(self.host.ids.uuid().to_string());
                    self.save(ctx, t.record, record)?;
                }
            }
            "DescribeTable" => {
                if let mcle_sdk::io::Body::Json(v) = &mut out.body {
                    v["Table"] = self.describe(ctx, &v["Table"]);
                }
            }
            "ListTables" => {
                if let mcle_sdk::io::Body::Json(v) = &mut out.body {
                    let mut names: Vec<String> = v["TableNames"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|n| n.as_str().map(str::to_string))
                        .collect();
                    names.sort();
                    if let Some(after) = body["ExclusiveStartTableName"].as_str() {
                        names.retain(|n| n.as_str() > after);
                    }
                    let limit = body["Limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
                    let more = names.len() > limit;
                    names.truncate(limit);
                    *v = json!({ "TableNames": names });
                    if more {
                        v["LastEvaluatedTableName"] = json!(names.last());
                    }
                }
            }
            "DeleteTable" => {
                let id = Self::table_id(ctx, &table);
                if !group.is_empty() {
                    self.leave_group(ctx, &id, &group)?;
                }
                self.items.drop_container(&ctx.sandbox, &id);
                self.forget_table(&ctx.sandbox, &id);
                if let mcle_sdk::io::Body::Json(v) = &mut out.body {
                    v["TableDescription"]["TableStatus"] = json!("DELETING");
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
