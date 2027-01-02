#![forbid(unsafe_code)]
//! The AWS Glue Data Catalog (databases, tables, partitions) and the definitions of crawlers,
//! jobs and connections. No crawl happens; jobs run only with `--sidecars`. `athena` reads the catalog from the same
//! store.

#[path = "../gen/mod.rs"]
pub mod gen;

mod avro;
mod catalog;
mod definitions;
mod expression;
mod runs;
mod schema;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const DATABASE: &str = "database";
const TABLE: &str = "table";
const PARTITION: &str = "partition";
const VERSION: &str = "tableversion";
const CRAWLER: &str = "crawler";
const JOB: &str = "job";
const CONNECTION: &str = "connection";
const TAGS: &str = "tags";
/// Joins partition values in a key.
const VALUE: char = '\u{1f}';
const PAGE: usize = 100;
const MAX_TAGS: usize = 50;

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidInputException")
}

fn missing(what: &str) -> CloudError {
    CloudError::invalid(format!("{what} not found.")).with_code("EntityNotFoundException")
}

fn exists(what: &str) -> CloudError {
    CloudError::invalid(format!("{what} already exists.")).with_code("AlreadyExistsException")
}

/// An operation that would run something.
fn refused(op: &str) -> CloudError {
    let mut e = CloudError::not_implemented("glue", op);
    e.message = format!("MCLE runs no crawlers or triggers, so {op} is not implemented.");
    e
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// Catalog names are case-insensitive and kept in lower case.
fn name_of(v: &Value, k: &str) -> Result<String, CloudError> {
    let name = text(v, k);
    if name.is_empty() || name.len() > 255 || name.chars().any(char::is_control) {
        return Err(invalid(format!("{k} must be 1 to 255 characters.")));
    }
    Ok(name.to_lowercase())
}

fn copy(from: &Value, to: &mut Value, members: &[&str]) {
    for m in members {
        if let Some(v) = from.get(*m).filter(|v| !v.is_null()) {
            to[*m] = v.clone();
        }
    }
}

const DATABASE_MEMBERS: [&str; 6] = [
    "Description",
    "LocationUri",
    "Parameters",
    "CreateTableDefaultPermissions",
    "TargetDatabase",
    "FederatedDatabase",
];
const TABLE_MEMBERS: [&str; 14] = [
    "Description",
    "Owner",
    "LastAccessTime",
    "LastAnalyzedTime",
    "Retention",
    "StorageDescriptor",
    "PartitionKeys",
    "ViewOriginalText",
    "ViewExpandedText",
    "TableType",
    "Parameters",
    "TargetTable",
    "FederatedTable",
    "ViewDefinition",
];
const PARTITION_MEMBERS: [&str; 4] = [
    "LastAccessTime",
    "StorageDescriptor",
    "Parameters",
    "LastAnalyzedTime",
];
const CRAWLER_MEMBERS: [&str; 12] = [
    "Role",
    "DatabaseName",
    "Description",
    "Targets",
    "Classifiers",
    "TablePrefix",
    "SchemaChangePolicy",
    "RecrawlPolicy",
    "LineageConfiguration",
    "LakeFormationConfiguration",
    "Configuration",
    "CrawlerSecurityConfiguration",
];
const JOB_MEMBERS: [&str; 22] = [
    "JobMode",
    "JobRunQueuingEnabled",
    "Description",
    "LogUri",
    "Role",
    "ExecutionProperty",
    "Command",
    "DefaultArguments",
    "NonOverridableArguments",
    "Connections",
    "MaxRetries",
    "AllocatedCapacity",
    "Timeout",
    "MaxCapacity",
    "WorkerType",
    "NumberOfWorkers",
    "SecurityConfiguration",
    "NotificationProperty",
    "GlueVersion",
    "ExecutionClass",
    "SourceControlDetails",
    "MaintenanceWindow",
];
const CONNECTION_MEMBERS: [&str; 9] = [
    "Description",
    "ConnectionType",
    "MatchCriteria",
    "ConnectionProperties",
    "SparkProperties",
    "AthenaProperties",
    "PythonProperties",
    "PhysicalConnectionRequirements",
    "AuthenticationConfiguration",
];

struct Glue {
    host: Host,
    records: Store<Value>,
    changes: Mutex<()>,
    runs: Arc<runs::Runs>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Glue {
        host: host.clone(),
        records: Store::new(host.state.clone(), "glue"),
        changes: Mutex::new(()),
        runs: runs::Runs::new(host, Store::new(host.state.clone(), "glue")),
    })
}

fn key(ctx: &RequestContext, kind: &str, id: &str) -> String {
    let (a, r) = location(ctx);
    format!("{a}/{r}/{kind}/{id}")
}

fn page(body: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let start = match body["NextToken"].as_str() {
        None | Some("") => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("NextToken is not valid."))?,
    };
    let size = body["MaxResults"]
        .as_u64()
        .map_or(PAGE, |n| (n as usize).clamp(1, 1000));
    let end = items.len().min(start.saturating_add(size));
    let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

/// Whether `name` fits a `GetTables` expression: alternatives of literals with `*` wildcards.
fn name_matches(expression: &str, name: &str) -> Result<bool, CloudError> {
    if expression.chars().any(|c| "\\^$+?()[]{}".contains(c)) {
        return Err(invalid(
            "MCLE supports table names, `*` and `|` in Expression, not other regular expressions.",
        ));
    }
    Ok(expression.split('|').any(|alternative| {
        let parts: Vec<&str> = alternative
            .split('*')
            .map(|p| p.trim_end_matches('.'))
            .collect();
        let (first, rest) = parts.split_first().unwrap_or((&"", &[]));
        let Some(mut left) = name.strip_prefix(&first.to_lowercase()) else {
            return false;
        };
        let Some((last, middle)) = rest.split_last() else {
            return left.is_empty();
        };
        for part in middle {
            match left.find(&part.to_lowercase()) {
                Some(i) => left = &left[i + part.len()..],
                None => return false,
            }
        }
        left.ends_with(&last.to_lowercase())
    }))
}

impl Glue {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn get(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        what: &str,
    ) -> Result<Value, CloudError> {
        self.records
            .get(&ctx.sandbox, &key(ctx, kind, id))
            .ok_or_else(|| missing(what))
    }

    fn put(&self, sb: &SandboxId, key: &str, v: &Value) -> Result<(), CloudError> {
        self.records.put(sb, key, v)?;
        Ok(())
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        v: &Value,
        what: &str,
    ) -> Result<(), CloudError> {
        if self
            .records
            .insert_new(&ctx.sandbox, &key(ctx, kind, id), v)?
        {
            Ok(())
        } else {
            Err(exists(what))
        }
    }

    fn delete(&self, ctx: &RequestContext, kind: &str, id: &str) {
        self.records.delete(&ctx.sandbox, &key(ctx, kind, id));
    }

    fn all(&self, ctx: &RequestContext, kind: &str, prefix: &str) -> Vec<(String, Value)> {
        let base = key(ctx, kind, "");
        self.records
            .list(&ctx.sandbox, &format!("{base}{prefix}"))
            .into_iter()
            .map(|(k, v)| (k.get(base.len()..).unwrap_or_default().to_string(), v))
            .collect()
    }

    fn values(&self, ctx: &RequestContext, kind: &str, prefix: &str) -> Vec<Value> {
        self.all(ctx, kind, prefix)
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn delete_under(&self, ctx: &RequestContext, kind: &str, prefix: &str) {
        for (id, _) in self.all(ctx, kind, prefix) {
            self.delete(ctx, kind, &id);
        }
    }

    // ----- tags

    fn arn(ctx: &RequestContext, rest: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:glue:{region}:{account}:{rest}")
    }

    fn tags(&self, ctx: &RequestContext, arn: &str) -> Map<String, Value> {
        self.records
            .get(&ctx.sandbox, &key(ctx, TAGS, arn))
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    fn add_tags(&self, ctx: &RequestContext, arn: &str, add: &Value) -> Result<(), CloudError> {
        let mut tags = self.tags(ctx, arn);
        for (k, v) in add.as_object().into_iter().flatten() {
            if k.is_empty() || k.len() > 128 || k.starts_with("aws:") {
                return Err(invalid(
                    "A tag key is 1 to 128 characters and not aws: prefixed.",
                ));
            }
            tags.insert(k.clone(), v.clone());
        }
        if tags.len() > MAX_TAGS {
            return Err(invalid(format!("A resource can have {MAX_TAGS} tags.")));
        }
        self.put(&ctx.sandbox, &key(ctx, TAGS, arn), &Value::Object(tags))
    }

    /// The canonical ARN of the taggable record `ResourceArn` names. A client that skips looking
    /// up its account, as the Terraform provider can, leaves the account empty.
    fn tagged(&self, ctx: &RequestContext, body: &Value) -> Result<String, CloudError> {
        let arn = text(body, "ResourceArn");
        let (account, region) = location(ctx);
        let found = arn
            .strip_prefix(&format!("arn:aws:glue:{region}:"))
            .and_then(|rest| rest.split_once(':'))
            .filter(|(a, _)| a.is_empty() || *a == account)
            .and_then(|(_, rest)| rest.split_once('/'))
            .filter(|(kind, id)| {
                [
                    DATABASE,
                    CRAWLER,
                    JOB,
                    CONNECTION,
                    definitions::TRIGGER,
                    definitions::WORKFLOW,
                    schema::REGISTRY,
                    schema::SCHEMA,
                ]
                .contains(kind)
                    && self
                        .records
                        .get(&ctx.sandbox, &key(ctx, kind, id))
                        .is_some()
            })
            .map(|(kind, id)| Self::arn(ctx, &format!("{kind}/{id}")));
        found.ok_or_else(|| missing(arn))
    }

    // ----- catalog

    fn database(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, DATABASE, name, &format!("Database {name}"))
    }

    fn table(&self, ctx: &RequestContext, db: &str, name: &str) -> Result<Value, CloudError> {
        self.database(ctx, db)?;
        self.get(
            ctx,
            TABLE,
            &format!("{db}/{name}"),
            &format!("Table {name}"),
        )
    }

    fn create_database(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let input = &body["DatabaseInput"];
        let name = name_of(input, "Name")?;
        let mut db = json!({"Name": name, "CreateTime": self.now(), "CatalogId": location(ctx).0});
        copy(input, &mut db, &DATABASE_MEMBERS);
        self.insert(ctx, DATABASE, &name, &db, &format!("Database {name}"))?;
        self.add_tags(
            ctx,
            &Self::arn(ctx, &format!("database/{name}")),
            &body["Tags"],
        )?;
        Ok(json!({}))
    }

    fn delete_database(&self, ctx: &RequestContext, name: &str) -> Result<(), CloudError> {
        self.database(ctx, name)?;
        for kind in [
            TABLE,
            PARTITION,
            VERSION,
            catalog::FUNCTION,
            catalog::INDEX,
            catalog::COLUMN_STATS,
            catalog::PARTITION_STATS,
        ] {
            self.delete_under(ctx, kind, &format!("{name}/"));
        }
        self.delete(ctx, DATABASE, name);
        self.delete(ctx, TAGS, &Self::arn(ctx, &format!("database/{name}")));
        Ok(())
    }

    fn create_table(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        for unsupported in ["OpenTableFormatInput", "TransactionId"] {
            if !body[unsupported].is_null() {
                return Err(invalid(format!("MCLE does not support {unsupported}.")));
            }
        }
        let db = name_of(body, "DatabaseName")?;
        self.database(ctx, &db)?;
        let input = &body["TableInput"];
        let name = name_of(input, "Name")?;
        let now = self.now();
        let mut table = json!({
            "Name": name, "DatabaseName": db, "CreateTime": now, "UpdateTime": now,
            "CatalogId": location(ctx).0, "VersionId": "0", "Retention": 0,
            "CreatedBy": ctx.principal.id, "IsRegisteredWithLakeFormation": false,
        });
        copy(input, &mut table, &TABLE_MEMBERS);
        // Older Terraform providers send an empty list of indexes.
        let indexes = body["PartitionIndexes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let indexes = catalog::check_indexes(&table, &indexes)?;
        self.insert(
            ctx,
            TABLE,
            &format!("{db}/{name}"),
            &table,
            &format!("Table {name}"),
        )?;
        self.save_indexes(ctx, &db, &name, &indexes)?;
        Ok(json!({}))
    }

    fn update_table(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        for unsupported in [
            "UpdateOpenTableFormatInput",
            "TransactionId",
            "ViewUpdateAction",
        ] {
            if !body[unsupported].is_null() {
                return Err(invalid(format!("MCLE does not support {unsupported}.")));
            }
        }
        let db = name_of(body, "DatabaseName")?;
        let input = &body["TableInput"];
        let name = name_of(input, "Name")?;
        let old = self.table(ctx, &db, &name)?;
        if body["VersionId"]
            .as_str()
            .is_some_and(|v| old["VersionId"] != v)
        {
            return Err(CloudError::conflict("The table version is not the latest.")
                .with_code("ConcurrentModificationException")
                .with_status(400));
        }
        let mut table =
            json!({"Name": name, "DatabaseName": db, "UpdateTime": self.now(), "Retention": 0});
        copy(
            &old,
            &mut table,
            &[
                "CreateTime",
                "CatalogId",
                "CreatedBy",
                "IsRegisteredWithLakeFormation",
            ],
        );
        copy(input, &mut table, &TABLE_MEMBERS);
        let version = text(&old, "VersionId").parse::<u64>().unwrap_or(0);
        if body["SkipArchive"] != true {
            self.put(
                &ctx.sandbox,
                &key(ctx, VERSION, &format!("{db}/{name}/{version:010}")),
                &old,
            )?;
        }
        table["VersionId"] = json!((version + 1).to_string());
        self.put(
            &ctx.sandbox,
            &key(ctx, TABLE, &format!("{db}/{name}")),
            &table,
        )?;
        Ok(json!({}))
    }

    fn delete_table(&self, ctx: &RequestContext, db: &str, name: &str) -> Result<(), CloudError> {
        self.table(ctx, db, name)?;
        for kind in [
            PARTITION,
            VERSION,
            catalog::INDEX,
            catalog::COLUMN_STATS,
            catalog::PARTITION_STATS,
        ] {
            self.delete_under(ctx, kind, &format!("{db}/{name}/"));
        }
        self.delete(ctx, TABLE, &format!("{db}/{name}"));
        Ok(())
    }

    fn versions(
        &self,
        ctx: &RequestContext,
        db: &str,
        name: &str,
    ) -> Result<Vec<Value>, CloudError> {
        let current = self.table(ctx, db, name)?;
        let mut all = self.values(ctx, VERSION, &format!("{db}/{name}/"));
        all.push(current);
        all.reverse();
        Ok(all
            .into_iter()
            .map(|t| json!({"VersionId": t["VersionId"], "Table": t}))
            .collect())
    }

    fn partition_id(table: &Value, values: &Value) -> Result<(String, Vec<String>), CloudError> {
        let keys = table["PartitionKeys"].as_array().map_or(0, Vec::len);
        let values: Vec<String> = values
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        if keys == 0 || values.len() != keys || values.iter().any(|v| v.contains(VALUE)) {
            return Err(invalid(format!(
                "The table has {keys} partition keys and {} values were given.",
                values.len()
            )));
        }
        let id = format!(
            "{}/{}/{}",
            text(table, "DatabaseName"),
            text(table, "Name"),
            values.join(&VALUE.to_string())
        );
        Ok((id, values))
    }

    fn partition(
        &self,
        ctx: &RequestContext,
        table: &Value,
        input: &Value,
    ) -> Result<(String, Value), CloudError> {
        let (id, values) = Self::partition_id(table, &input["Values"])?;
        let mut p = json!({
            "Values": values, "DatabaseName": table["DatabaseName"], "TableName": table["Name"],
            "CreationTime": self.now(), "CatalogId": location(ctx).0,
        });
        copy(input, &mut p, &PARTITION_MEMBERS);
        Ok((id, p))
    }

    fn create_partition(
        &self,
        ctx: &RequestContext,
        table: &Value,
        input: &Value,
    ) -> Result<(), CloudError> {
        let (id, p) = self.partition(ctx, table, input)?;
        self.insert(ctx, PARTITION, &id, &p, "Partition")
    }

    fn update_partition(
        &self,
        ctx: &RequestContext,
        table: &Value,
        body: &Value,
    ) -> Result<(), CloudError> {
        let (old, _) = Self::partition_id(table, &body["PartitionValueList"])?;
        let was = self.get(ctx, PARTITION, &old, "Partition")?;
        let (new, mut p) = self.partition(ctx, table, &body["PartitionInput"])?;
        p["CreationTime"] = was["CreationTime"].clone();
        if new == old {
            self.put(&ctx.sandbox, &key(ctx, PARTITION, &new), &p)?;
        } else {
            self.insert(ctx, PARTITION, &new, &p, "Partition")?;
            self.delete(ctx, PARTITION, &old);
        }
        Ok(())
    }

    fn partitions(
        &self,
        ctx: &RequestContext,
        table: &Value,
        body: &Value,
    ) -> Result<Vec<Value>, CloudError> {
        for unsupported in ["Segment", "TransactionId", "QueryAsOfTime"] {
            if !body[unsupported].is_null() {
                return Err(invalid(format!("MCLE does not support {unsupported}.")));
            }
        }
        let prefix = format!("{}/{}/", text(table, "DatabaseName"), text(table, "Name"));
        let mut all = self.values(ctx, PARTITION, &prefix);
        let expression = text(body, "Expression");
        if !expression.trim().is_empty() {
            let unsupported = || {
                invalid(format!(
                    "Unsupported expression {expression:?}: MCLE compares partition keys with \
                     literals, joined with AND, OR and parentheses."
                ))
            };
            let parsed = expression::parse(expression).ok_or_else(unsupported)?;
            let keys = table["PartitionKeys"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mut kept = Vec::new();
            for p in all {
                let value_of = |column: &str| {
                    let i = keys
                        .iter()
                        .position(|k| text(k, "Name").eq_ignore_ascii_case(column))?;
                    let kind = text(&keys[i], "Type").to_ascii_lowercase();
                    let numeric = [
                        "int", "bigint", "smallint", "tinyint", "double", "float", "long",
                    ]
                    .contains(&kind.as_str())
                        || kind.starts_with("decimal");
                    Some((p["Values"][i].as_str()?.to_string(), numeric))
                };
                if parsed.holds(&value_of).ok_or_else(unsupported)? {
                    kept.push(p);
                }
            }
            all = kept;
        }
        if body["ExcludeColumnSchema"] == true {
            for p in &mut all {
                if let Some(sd) = p["StorageDescriptor"].as_object_mut() {
                    sd.remove("Columns");
                }
            }
        }
        Ok(all)
    }

    // ----- crawlers, jobs, connections

    fn crawler(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, CRAWLER, name, &format!("Crawler {name}"))
    }

    fn set_crawler(
        &self,
        ctx: &RequestContext,
        body: &Value,
        create: bool,
    ) -> Result<Value, CloudError> {
        let name = text(body, "Name").to_string();
        if name.is_empty() {
            return Err(invalid("Name is required."));
        }
        let now = self.now();
        let mut c = if create {
            if text(body, "Role").is_empty() || !body["Targets"].is_object() {
                return Err(invalid("Role and Targets are required."));
            }
            json!({
                "Name": name, "State": "READY", "CreationTime": now, "Version": 1,
                "CrawlElapsedTime": 0, "Classifiers": [],
                "SchemaChangePolicy": {"UpdateBehavior": "UPDATE_IN_DATABASE",
                                       "DeleteBehavior": "DEPRECATE_IN_DATABASE"},
                "RecrawlPolicy": {"RecrawlBehavior": "CRAWL_EVERYTHING"},
                "LineageConfiguration": {"CrawlerLineageSettings": "DISABLE"},
            })
        } else {
            let mut c = self.crawler(ctx, &name)?;
            c["Version"] = json!(c["Version"].as_u64().unwrap_or(0) + 1);
            c
        };
        c["LastUpdated"] = json!(now);
        copy(body, &mut c, &CRAWLER_MEMBERS);
        if let Some(expression) = body["Schedule"].as_str() {
            if expression.is_empty() {
                if let Some(o) = c.as_object_mut() {
                    o.remove("Schedule");
                }
            } else {
                c["Schedule"] = json!({"ScheduleExpression": expression, "State": "SCHEDULED"});
            }
        }
        if create {
            self.insert(ctx, CRAWLER, &name, &c, &format!("Crawler {name}"))?;
            self.add_tags(
                ctx,
                &Self::arn(ctx, &format!("crawler/{name}")),
                &body["Tags"],
            )?;
        } else {
            self.put(&ctx.sandbox, &key(ctx, CRAWLER, &name), &c)?;
        }
        Ok(json!({}))
    }

    fn job(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, JOB, name, &format!("Job {name}"))
    }

    fn finish_job(job: &mut Value) -> Result<(), CloudError> {
        if text(job, "Role").is_empty() || text(&job["Command"], "Name").is_empty() {
            return Err(invalid("Role and Command.Name are required."));
        }
        if !job["WorkerType"].is_null() && !job["MaxCapacity"].is_null() {
            return Err(invalid(
                "Give MaxCapacity or WorkerType with NumberOfWorkers, not both.",
            ));
        }
        if job["ExecutionProperty"]["MaxConcurrentRuns"].is_null() {
            job["ExecutionProperty"] = json!({"MaxConcurrentRuns": 1});
        }
        if job["MaxRetries"].is_null() {
            job["MaxRetries"] = json!(0);
        }
        if job["Timeout"].is_null() {
            job["Timeout"] = json!(2880);
        }
        if job["GlueVersion"].is_null() {
            job["GlueVersion"] = json!("5.0");
        }
        Ok(())
    }

    fn create_job(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        if !body["CodeGenConfigurationNodes"].is_null() {
            return Err(invalid("MCLE does not support CodeGenConfigurationNodes."));
        }
        let name = text(body, "Name").to_string();
        if name.is_empty() {
            return Err(invalid("Name is required."));
        }
        let now = self.now();
        let mut job = json!({"Name": name, "CreatedOn": now, "LastModifiedOn": now});
        copy(body, &mut job, &JOB_MEMBERS);
        Self::finish_job(&mut job)?;
        self.insert(ctx, JOB, &name, &job, &format!("Job {name}"))?;
        self.add_tags(ctx, &Self::arn(ctx, &format!("job/{name}")), &body["Tags"])?;
        Ok(json!({ "Name": name }))
    }

    /// `UpdateJob` replaces the definition with `JobUpdate`.
    fn update_job(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "JobName").to_string();
        let old = self.job(ctx, &name)?;
        let update = &body["JobUpdate"];
        if !update["CodeGenConfigurationNodes"].is_null() {
            return Err(invalid("MCLE does not support CodeGenConfigurationNodes."));
        }
        let mut job =
            json!({"Name": name, "CreatedOn": old["CreatedOn"], "LastModifiedOn": self.now()});
        copy(update, &mut job, &JOB_MEMBERS);
        Self::finish_job(&mut job)?;
        self.put(&ctx.sandbox, &key(ctx, JOB, &name), &job)?;
        Ok(json!({ "JobName": name }))
    }

    fn set_connection(
        &self,
        ctx: &RequestContext,
        body: &Value,
        create: bool,
    ) -> Result<Value, CloudError> {
        let input = &body["ConnectionInput"];
        if input["ValidateCredentials"] == true {
            return Err(invalid("MCLE cannot validate credentials."));
        }
        let name = text(input, "Name").to_string();
        if name.is_empty() || text(input, "ConnectionType").is_empty() {
            return Err(invalid("Name and ConnectionType are required."));
        }
        let old_name = if create {
            name.clone()
        } else {
            text(body, "Name").to_string()
        };
        let now = self.now();
        let mut c = json!({"Name": name, "Status": "READY", "CreationTime": now,
                           "LastUpdatedTime": now, "LastUpdatedBy": ctx.principal.id});
        copy(input, &mut c, &CONNECTION_MEMBERS);
        if create {
            self.insert(ctx, CONNECTION, &name, &c, &format!("Connection {name}"))?;
            self.add_tags(
                ctx,
                &Self::arn(ctx, &format!("connection/{name}")),
                &body["Tags"],
            )?;
            return Ok(json!({"CreateConnectionStatus": "READY"}));
        }
        let old = self.get(
            ctx,
            CONNECTION,
            &old_name,
            &format!("Connection {old_name}"),
        )?;
        c["CreationTime"] = old["CreationTime"].clone();
        if old_name != name {
            return Err(invalid("A connection cannot be renamed."));
        }
        self.put(&ctx.sandbox, &key(ctx, CONNECTION, &name), &c)?;
        Ok(json!({}))
    }

    fn connection_out(mut c: Value, hide: bool) -> Value {
        if hide {
            if let Some(p) = c["ConnectionProperties"].as_object_mut() {
                p.remove("PASSWORD");
                p.remove("ENCRYPTED_PASSWORD");
            }
        }
        c
    }

    fn remove_named(&self, ctx: &RequestContext, kind: &str, name: &str) {
        self.delete(ctx, kind, name);
        self.delete(ctx, TAGS, &Self::arn(ctx, &format!("{kind}/{name}")));
    }

    /// The names of `kind` whose tags include every one of `Tags`.
    fn names(&self, ctx: &RequestContext, kind: &str, body: &Value) -> Vec<Value> {
        let want = body["Tags"].as_object();
        self.all(ctx, kind, "")
            .into_iter()
            .filter(|(name, _)| {
                want.is_none_or(|want| {
                    let tags = self.tags(ctx, &Self::arn(ctx, &format!("{kind}/{name}")));
                    want.iter().all(|(k, v)| tags.get(k) == Some(v))
                })
            })
            .map(|(name, _)| json!(name))
            .collect()
    }

    /// The names in `member` as `{found}` and `{missing}`.
    fn batch(&self, ctx: &RequestContext, kind: &str, names: &Value) -> (Vec<Value>, Vec<Value>) {
        let (mut found, mut lost) = (Vec::new(), Vec::new());
        for n in names.as_array().into_iter().flatten() {
            match n
                .as_str()
                .and_then(|n| self.records.get(&ctx.sandbox, &key(ctx, kind, n)))
            {
                Some(v) => found.push(v),
                None => lost.push(n.clone()),
            }
        }
        (found, lost)
    }

    fn serve(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        // GetCatalog and DeleteCatalog name another catalog by its id.
        if !matches!(op, "GetCatalog" | "DeleteCatalog")
            && body["CatalogId"]
                .as_str()
                .is_some_and(|c| !c.is_empty() && c != location(ctx).0)
        {
            return Err(invalid("MCLE only serves the caller's own catalog."));
        }
        let _guard = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        let db = || name_of(body, "DatabaseName");
        let table = || self.table(ctx, &db()?, &name_of(body, "TableName")?);
        let error = |e: CloudError| json!({"ErrorCode": e.code, "ErrorMessage": e.message});
        match op {
            "CreateDatabase" => self.create_database(ctx, body),
            "GetDatabase" => {
                Ok(json!({ "Database": self.database(ctx, &name_of(body, "Name")?)? }))
            }
            "GetDatabases" => page(body, "DatabaseList", self.values(ctx, DATABASE, "")),
            "UpdateDatabase" => {
                let name = name_of(body, "Name")?;
                let old = self.database(ctx, &name)?;
                let input = &body["DatabaseInput"];
                if name_of(input, "Name")? != name {
                    return Err(invalid("A database cannot be renamed."));
                }
                let mut new = json!({"Name": name, "CreateTime": old["CreateTime"], "CatalogId": old["CatalogId"]});
                copy(input, &mut new, &DATABASE_MEMBERS);
                self.put(&ctx.sandbox, &key(ctx, DATABASE, &name), &new)?;
                Ok(json!({}))
            }
            "DeleteDatabase" => {
                self.delete_database(ctx, &name_of(body, "Name")?)?;
                Ok(json!({}))
            }
            "CreateTable" => self.create_table(ctx, body),
            "GetTable" => Ok(json!({ "Table": self.table(ctx, &db()?, &name_of(body, "Name")?)? })),
            "GetTables" => {
                let db = db()?;
                self.database(ctx, &db)?;
                let mut tables = Vec::new();
                for t in self.values(ctx, TABLE, &format!("{db}/")) {
                    let keep = match body["Expression"].as_str() {
                        Some(e) if !e.is_empty() => name_matches(e, text(&t, "Name"))?,
                        _ => true,
                    };
                    if keep {
                        tables.push(t);
                    }
                }
                page(body, "TableList", tables)
            }
            "UpdateTable" => self.update_table(ctx, body),
            "DeleteTable" => {
                self.delete_table(ctx, &db()?, &name_of(body, "Name")?)?;
                Ok(json!({}))
            }
            "BatchDeleteTable" => {
                let db = db()?;
                self.database(ctx, &db)?;
                let errors: Vec<Value> = body["TablesToDelete"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter_map(|n| {
                        let e = self.delete_table(ctx, &db, &n.to_lowercase()).err()?;
                        Some(json!({"TableName": n, "ErrorDetail": error(e)}))
                    })
                    .collect();
                Ok(json!({ "Errors": errors }))
            }
            "GetTableVersions" => {
                let all = self.versions(ctx, &db()?, &name_of(body, "TableName")?)?;
                page(body, "TableVersions", all)
            }
            "GetTableVersion" => {
                let all = self.versions(ctx, &db()?, &name_of(body, "TableName")?)?;
                let want = body["VersionId"].as_str();
                let v = all
                    .into_iter()
                    .find(|v| want.is_none_or(|w| v["VersionId"] == w))
                    .ok_or_else(|| missing("Table version"))?;
                Ok(json!({ "TableVersion": v }))
            }
            "CreatePartition" => {
                self.create_partition(ctx, &table()?, &body["PartitionInput"])?;
                Ok(json!({}))
            }
            "BatchCreatePartition" => {
                let table = table()?;
                let errors: Vec<Value> = body["PartitionInputList"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| {
                        let e = self.create_partition(ctx, &table, p).err()?;
                        Some(json!({"PartitionValues": p["Values"], "ErrorDetail": error(e)}))
                    })
                    .collect();
                Ok(json!({ "Errors": errors }))
            }
            "GetPartition" => {
                let (id, _) = Self::partition_id(&table()?, &body["PartitionValues"])?;
                Ok(json!({ "Partition": self.get(ctx, PARTITION, &id, "Partition")? }))
            }
            "GetPartitions" => {
                let all = self.partitions(ctx, &table()?, body)?;
                page(body, "Partitions", all)
            }
            "BatchGetPartition" => {
                let table = table()?;
                let (mut found, mut unprocessed) = (Vec::new(), Vec::new());
                for wanted in body["PartitionsToGet"].as_array().into_iter().flatten() {
                    match Self::partition_id(&table, &wanted["Values"])
                        .and_then(|(id, _)| self.get(ctx, PARTITION, &id, "Partition"))
                    {
                        Ok(p) => found.push(p),
                        Err(_) => unprocessed.push(wanted.clone()),
                    }
                }
                Ok(json!({"Partitions": found, "UnprocessedKeys": unprocessed}))
            }
            "UpdatePartition" => {
                self.update_partition(ctx, &table()?, body)?;
                Ok(json!({}))
            }
            "DeletePartition" => {
                let (id, _) = Self::partition_id(&table()?, &body["PartitionValues"])?;
                self.get(ctx, PARTITION, &id, "Partition")?;
                self.delete(ctx, PARTITION, &id);
                self.delete_under(ctx, catalog::PARTITION_STATS, &format!("{id}/"));
                Ok(json!({}))
            }
            "BatchDeletePartition" => {
                let table = table()?;
                let mut errors = Vec::new();
                for wanted in body["PartitionsToDelete"].as_array().into_iter().flatten() {
                    let deleted =
                        Self::partition_id(&table, &wanted["Values"]).and_then(|(id, _)| {
                            self.get(ctx, PARTITION, &id, "Partition")?;
                            self.delete(ctx, PARTITION, &id);
                            self.delete_under(ctx, catalog::PARTITION_STATS, &format!("{id}/"));
                            Ok(())
                        });
                    if let Err(e) = deleted {
                        errors.push(
                            json!({"PartitionValues": wanted["Values"], "ErrorDetail": error(e)}),
                        );
                    }
                }
                Ok(json!({ "Errors": errors }))
            }
            "CreateCrawler" => self.set_crawler(ctx, body, true),
            "UpdateCrawler" => self.set_crawler(ctx, body, false),
            "GetCrawler" => Ok(json!({ "Crawler": self.crawler(ctx, text(body, "Name"))? })),
            "GetCrawlers" => page(body, "Crawlers", self.values(ctx, CRAWLER, "")),
            "ListCrawlers" => page(body, "CrawlerNames", self.names(ctx, CRAWLER, body)),
            "BatchGetCrawlers" => {
                let (found, lost) = self.batch(ctx, CRAWLER, &body["CrawlerNames"]);
                Ok(json!({"Crawlers": found, "CrawlersNotFound": lost}))
            }
            "DeleteCrawler" => {
                let name = text(body, "Name");
                self.crawler(ctx, name)?;
                self.remove_named(ctx, CRAWLER, name);
                Ok(json!({}))
            }
            "StartCrawler" => {
                self.crawler(ctx, text(body, "Name"))?;
                Err(refused("StartCrawler"))
            }
            "StopCrawler" => {
                self.crawler(ctx, text(body, "Name"))?;
                Err(CloudError::invalid("The crawler is not running.")
                    .with_code("CrawlerNotRunningException"))
            }
            "CreateJob" => self.create_job(ctx, body),
            "UpdateJob" => self.update_job(ctx, body),
            "GetJob" => Ok(json!({ "Job": self.job(ctx, text(body, "JobName"))? })),
            "GetJobs" => page(body, "Jobs", self.values(ctx, JOB, "")),
            "ListJobs" => page(body, "JobNames", self.names(ctx, JOB, body)),
            "BatchGetJobs" => {
                let (found, lost) = self.batch(ctx, JOB, &body["JobNames"]);
                Ok(json!({"Jobs": found, "JobsNotFound": lost}))
            }
            // Deleting a job that does not exist succeeds.
            "DeleteJob" => {
                let name = text(body, "JobName");
                self.remove_named(ctx, JOB, name);
                Ok(json!({ "JobName": name }))
            }
            "CreateConnection" => self.set_connection(ctx, body, true),
            "UpdateConnection" => self.set_connection(ctx, body, false),
            "GetConnection" => {
                let name = text(body, "Name");
                let c = self.get(ctx, CONNECTION, name, &format!("Connection {name}"))?;
                Ok(json!({ "Connection": Self::connection_out(c, body["HidePassword"] == true) }))
            }
            "GetConnections" => {
                if !body["Filter"].is_null() {
                    return Err(invalid("MCLE does not filter connections."));
                }
                let hide = body["HidePassword"] == true;
                let list = self
                    .values(ctx, CONNECTION, "")
                    .into_iter()
                    .map(|c| Self::connection_out(c, hide))
                    .collect();
                page(body, "ConnectionList", list)
            }
            "DeleteConnection" => {
                let name = text(body, "ConnectionName");
                self.get(ctx, CONNECTION, name, &format!("Connection {name}"))?;
                self.remove_named(ctx, CONNECTION, name);
                Ok(json!({}))
            }
            "TagResource" => {
                let arn = self.tagged(ctx, body)?;
                self.add_tags(ctx, &arn, &body["TagsToAdd"])?;
                Ok(json!({}))
            }
            "UntagResource" => {
                let arn = self.tagged(ctx, body)?;
                let mut tags = self.tags(ctx, &arn);
                for k in body["TagsToRemove"].as_array().into_iter().flatten() {
                    tags.remove(k.as_str().unwrap_or_default());
                }
                self.put(&ctx.sandbox, &key(ctx, TAGS, &arn), &Value::Object(tags))?;
                Ok(json!({}))
            }
            "GetTags" => Ok(json!({ "Tags": self.tags(ctx, &self.tagged(ctx, body)?) })),
            "GetPartitionIndexes"
            | "CreatePartitionIndex"
            | "DeletePartitionIndex"
            | "CreateUserDefinedFunction"
            | "GetUserDefinedFunction"
            | "GetUserDefinedFunctions"
            | "UpdateUserDefinedFunction"
            | "DeleteUserDefinedFunction"
            | "GetColumnStatisticsForTable"
            | "UpdateColumnStatisticsForTable"
            | "DeleteColumnStatisticsForTable"
            | "GetColumnStatisticsForPartition"
            | "UpdateColumnStatisticsForPartition"
            | "DeleteColumnStatisticsForPartition"
            | "BatchUpdatePartition"
            | "GetResourcePolicy"
            | "PutResourcePolicy"
            | "DeleteResourcePolicy"
            | "CreateCatalog"
            | "GetCatalog"
            | "GetCatalogs"
            | "DeleteCatalog"
            | "ImportCatalogToGlue"
            | "GetCatalogImportStatus" => self.catalog_op(ctx, op, body),
            name if name.contains("Registr") || name.contains("Schema") => {
                self.schema_op(ctx, name, body)
            }
            name => self.definition_op(ctx, name, body),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Glue {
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
        let body = &input.body;
        Ok(OpOutput::json(match meta.name {
            "StartJobRun" => self.runs.start(ctx, body).await?,
            "GetJobRun" => self.runs.get(ctx, body)?,
            "GetJobRuns" => self.runs.list(ctx, body)?,
            "BatchStopJobRun" => self.runs.stop(ctx, body)?,
            name => self.serve(ctx, name, body)?,
        }))
    }
}
