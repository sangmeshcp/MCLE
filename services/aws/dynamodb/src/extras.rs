//! Kinesis streaming destinations, the 2017.11.29 global tables, contributor insights and the
//! account's limits and endpoints.

use crate::replicas::{self, VERSION};
use crate::{err, invalid, scope, DynamoDb, Table};
use base64::Engine as _;
use mcle_cloud_aws::targets::{self, Call};
use mcle_engine_kvdoc::{ChangeKind, ChangeRecord};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CloudId, Principal, RequestContext, SandboxId, Store};
use serde_json::{json, Map, Value};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
pub(crate) const OLD_VERSION: &str = "2017.11.29";
/// How many records one `PutRecords` call carries.
const BATCH: usize = 500;

fn global_not_found(name: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "GlobalTableNotFoundException",
        format!("Global table with name '{name}' does not exist"),
    )
}

fn active(destination: &Value) -> bool {
    destination["DestinationStatus"] == "ACTIVE"
}

impl DynamoDb {
    /// Streaming destinations, by table record id.
    fn destinations(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "dynamodb-kinesis")
    }

    fn global_tables(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "dynamodb-global-tables")
    }

    fn insights(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "dynamodb-contributor-insights")
    }

    /// Whether changes to the container `id` are still wanted by a streaming destination.
    pub(crate) fn streams_out(&self, sb: &SandboxId, id: &str) -> bool {
        self.destinations()
            .get(sb, id)
            .is_some_and(|d| d.as_array().is_some_and(|a| a.iter().any(active)))
    }

    /// Drops what is kept beside a table that is deleted.
    pub(crate) fn forget_table(&self, sb: &SandboxId, id: &str) {
        self.destinations().delete(sb, id);
        let insights = self.insights();
        for (k, _) in insights.list(sb, &format!("{id}/")) {
            insights.delete(sb, &k);
        }
    }

    pub(crate) async fn kinesis_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let t = self.table(ctx, body["TableName"].as_str().unwrap_or_default())?;
        let sb = &ctx.sandbox;
        let id = t.record.id.clone();
        let mut all = self
            .destinations()
            .get(sb, &id)
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        if op == "DescribeKinesisStreamingDestination" {
            let list: Vec<Value> = all
                .iter()
                .map(|d| {
                    let mut d = d.clone();
                    if let Some(o) = d.as_object_mut() {
                        o.remove("_after");
                    }
                    d
                })
                .collect();
            return Ok(json!({"TableName": t.name, "KinesisDataStreamDestinations": list}));
        }
        let arn = body["StreamArn"].as_str().unwrap_or_default().to_string();
        let found = all.iter().position(|d| d["StreamArn"] == arn.as_str());
        let configuration = match op {
            "UpdateKinesisStreamingDestination" => "UpdateKinesisStreamingConfiguration",
            _ => "EnableKinesisStreamingConfiguration",
        };
        let precision = body[configuration]["ApproximateCreationDateTimePrecision"].as_str();
        if precision.is_some_and(|p| !matches!(p, "MILLISECOND" | "MICROSECOND")) {
            return Err(invalid("Unknown ApproximateCreationDateTimePrecision"));
        }
        let in_use = |msg: &str| err(ErrorKind::Conflict, "ResourceInUseException", msg);
        let missing = || {
            err(
                ErrorKind::NotFound,
                "ResourceNotFoundException",
                "The table has no active destination for that stream",
            )
        };
        let mut out = json!({"TableName": t.name, "StreamArn": arn});
        match op {
            "EnableKinesisStreamingDestination" => {
                if found.is_some_and(|i| active(&all[i])) {
                    return Err(in_use("The destination is already active"));
                }
                self.check_stream(ctx, &arn).await?;
                // Change capture runs whether or not the table has a DynamoDB stream.
                let was_on = t.stream.is_some() || self.streams_out(sb, &id);
                if !was_on {
                    self.items
                        .set_stream(sb, &t.container, true)
                        .map_err(|e| invalid(e.message))?;
                }
                let after = self
                    .items
                    .stream_bounds(sb, &t.container)
                    .map_or(0, |(_, last)| last);
                let mut d = json!({
                    "StreamArn": arn,
                    "DestinationStatus": "ACTIVE",
                    "ApproximateCreationDateTimePrecision": precision.unwrap_or("MILLISECOND"),
                    "_after": after,
                });
                match found {
                    Some(i) => std::mem::swap(&mut all[i], &mut d),
                    None => all.push(d),
                }
                out["DestinationStatus"] = json!("ENABLING");
                if let Some(c) = body.get(configuration) {
                    out[configuration] = c.clone();
                }
                self.destinations().put(sb, &id, &json!(all))?;
            }
            "DisableKinesisStreamingDestination" => {
                let i = found.filter(|i| active(&all[*i])).ok_or_else(missing)?;
                all[i]["DestinationStatus"] = json!("DISABLED");
                self.destinations().put(sb, &id, &json!(all))?;
                if t.stream.is_none() && !all.iter().any(active) {
                    self.items
                        .set_stream(sb, &t.container, false)
                        .map_err(|e| invalid(e.message))?;
                }
                out["DestinationStatus"] = json!("DISABLING");
            }
            _ => {
                let i = found.filter(|i| active(&all[*i])).ok_or_else(missing)?;
                let precision = precision
                    .ok_or_else(|| invalid("UpdateKinesisStreamingConfiguration is required"))?;
                if all[i]["ApproximateCreationDateTimePrecision"] == precision {
                    return Err(invalid("The destination already has that precision"));
                }
                all[i]["ApproximateCreationDateTimePrecision"] = json!(precision);
                self.destinations().put(sb, &id, &json!(all))?;
                out["DestinationStatus"] = json!("UPDATING");
                out[configuration] = body[configuration].clone();
            }
        }
        Ok(out)
    }

    /// Calls Kinesis as DynamoDB, in the stream's own region.
    async fn kinesis(
        &self,
        sb: &SandboxId,
        stream: &str,
        op: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let (region, account) = targets::location(stream);
        let who = targets::As {
            sandbox: sb,
            principal: Principal {
                cloud: Some(CloudId::AWS),
                id: "dynamodb.amazonaws.com".into(),
                kind: "service".into(),
                access_key: None,
                account: Some(account),
                region: Some(region),
                claims: json!({ "service": "dynamodb" }),
            },
            origin: targets::resource_id(stream),
            depth: 1,
        };
        targets::invoke(&self.host, who, stream, Call::new("kinesis", op, body))
            .await
            .map(|out| targets::response_json(&out))
    }

    async fn check_stream(&self, ctx: &RequestContext, arn: &str) -> Result<(), CloudError> {
        if !arn.starts_with("arn:") || !arn.contains(":stream/") {
            return Err(invalid("StreamArn is not a Kinesis stream ARN"));
        }
        self.kinesis(
            &ctx.sandbox,
            arn,
            "DescribeStreamSummary",
            json!({ "StreamARN": arn }),
        )
        .await
        .map(|_| ())
        .map_err(|_| {
            err(
                ErrorKind::NotFound,
                "ResourceNotFoundException",
                format!("Kinesis stream {arn} was not found"),
            )
        })
    }

    /// Sends the changes not yet delivered to every active destination. A stream that
    /// refuses them is tried again after the next request.
    pub(crate) async fn deliver_changes(&self, sb: &SandboxId) {
        let store = self.destinations();
        if store.list(sb, "").is_empty() {
            return;
        }
        let _one = self.delivering.lock().await;
        for (id, list) in store.list(sb, "") {
            let Some(record) = self.generic.engine().get(sb, "table", &id) else {
                continue;
            };
            let table = Table::from_record(record);
            for destination in list.as_array().into_iter().flatten() {
                if !active(destination) {
                    continue;
                }
                let stream = destination["StreamArn"].as_str().unwrap_or_default();
                let mut after = destination["_after"].as_u64().unwrap_or(0);
                loop {
                    let changes = self.items.changes(sb, &table.container, after, BATCH);
                    let Some(last) = changes.last().map(|c| c.seq) else {
                        break;
                    };
                    let records: Vec<Value> = changes
                        .iter()
                        .map(|c| kinesis_record(&table, &id, destination, c))
                        .collect();
                    let body = json!({"StreamARN": stream, "Records": records});
                    if self.kinesis(sb, stream, "PutRecords", body).await.is_err() {
                        break;
                    }
                    after = last;
                    self.delivered(sb, &id, stream, after);
                }
            }
        }
    }

    fn delivered(&self, sb: &SandboxId, id: &str, stream: &str, after: u64) {
        let _tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let store = self.destinations();
        let Some(mut list) = store.get(sb, id) else {
            return;
        };
        for d in list.as_array_mut().into_iter().flatten() {
            if d["StreamArn"] == stream {
                d["_after"] = json!(after);
            }
        }
        // A cursor that is not saved only means the records are sent again.
        let _ = store.put(sb, id, &list);
    }

    pub(crate) fn account_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        Ok(match op {
            "DescribeLimits" => json!({
                "AccountMaxReadCapacityUnits": 80000, "AccountMaxWriteCapacityUnits": 80000,
                "TableMaxReadCapacityUnits": 40000, "TableMaxWriteCapacityUnits": 40000,
            }),
            "DescribeEndpoints" => {
                let url = self.host.config().public_base_url;
                let address = url
                    .split_once("://")
                    .map_or(url.as_str(), |(_, rest)| rest)
                    .trim_end_matches('/');
                json!({"Endpoints": [{"Address": address, "CachePeriodInMinutes": 1440}]})
            }
            "UpdateContributorInsights" | "DescribeContributorInsights" => {
                let t = self.table(ctx, body["TableName"].as_str().unwrap_or_default())?;
                let index = body["IndexName"].as_str();
                if let Some(i) = index {
                    t.index(i)?;
                }
                let key = format!("{}/{}", t.record.id, index.unwrap_or_default());
                let mut current = self
                    .insights()
                    .get(&ctx.sandbox, &key)
                    .unwrap_or_else(|| json!({"ContributorInsightsStatus": "DISABLED"}));
                let mut out = json!({"TableName": t.name});
                if let Some(i) = index {
                    out["IndexName"] = json!(i);
                }
                if op == "UpdateContributorInsights" {
                    let (status, now) = match body["ContributorInsightsAction"].as_str() {
                        Some("ENABLE") => ("ENABLING", "ENABLED"),
                        Some("DISABLE") => ("DISABLING", "DISABLED"),
                        _ => return Err(invalid("ContributorInsightsAction is ENABLE or DISABLE")),
                    };
                    current["ContributorInsightsStatus"] = json!(now);
                    current["LastUpdateDateTime"] = json!(self.host.clock.now().unix_timestamp());
                    current["TableName"] = json!(t.name);
                    if let Some(i) = index {
                        current["IndexName"] = json!(i);
                    }
                    if let Some(mode) = body["ContributorInsightsMode"].as_str() {
                        current["ContributorInsightsMode"] = json!(mode);
                    }
                    self.insights().put(&ctx.sandbox, &key, &current)?;
                    out["ContributorInsightsStatus"] = json!(status);
                } else {
                    out["ContributorInsightsStatus"] = current["ContributorInsightsStatus"].clone();
                    out["ContributorInsightsRuleList"] = json!([]);
                    if let Some(at) = current.get("LastUpdateDateTime") {
                        out["LastUpdateDateTime"] = at.clone();
                    }
                }
                if let Some(mode) = current.get("ContributorInsightsMode") {
                    out["ContributorInsightsMode"] = mode.clone();
                }
                out
            }
            "ListContributorInsights" => {
                let (account, region) = scope(ctx);
                let prefix = match body["TableName"].as_str() {
                    Some(name) => format!("{}/", self.table(ctx, name)?.record.id),
                    None => format!("{account}/{region}/"),
                };
                let mut all = self.insights().list(&ctx.sandbox, &prefix);
                all.sort_by(|a, b| a.0.cmp(&b.0));
                let after = body["NextToken"].as_str().unwrap_or_default();
                all.retain(|(k, _)| k.as_str() > after);
                let limit = body["MaxResults"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
                let next = (all.len() > limit).then(|| all[limit - 1].0.clone());
                let summaries: Vec<Value> = all
                    .into_iter()
                    .take(limit)
                    .map(|(_, mut v)| {
                        if let Some(o) = v.as_object_mut() {
                            o.remove("LastUpdateDateTime");
                        }
                        v
                    })
                    .collect();
                let mut out = json!({ "ContributorInsightsSummaries": summaries });
                if let Some(n) = next {
                    out["NextToken"] = json!(n);
                }
                out
            }
            _ => return Err(CloudError::not_implemented("dynamodb", op)),
        })
    }

    /// The table named `name` in `region`, as a member a global table can take.
    fn member(&self, ctx: &RequestContext, name: &str, region: &str) -> Result<Table, CloudError> {
        let (account, _) = scope(ctx);
        let id = format!("{account}/{region}/{name}");
        let record = self
            .generic
            .engine()
            .get(&ctx.sandbox, "table", &id)
            .ok_or_else(|| {
                err(
                    ErrorKind::NotFound,
                    "TableNotFoundException",
                    format!("Table {name} does not exist in region {region}"),
                )
            })?;
        let t = Table::from_record(record);
        if t.stream.as_deref() != Some("NEW_AND_OLD_IMAGES") {
            return Err(invalid(format!(
                "Table {name} in {region} needs a stream with NEW_AND_OLD_IMAGES"
            )));
        }
        if !replicas::regions(&t.record.body).is_empty() {
            return Err(invalid(format!(
                "Table {name} in {region} is already part of a global table"
            )));
        }
        if !self.items.scan(&ctx.sandbox, &t.container, None).is_empty() {
            return Err(invalid(format!("Table {name} in {region} is not empty")));
        }
        Ok(t)
    }

    /// The members of the global table `name`, and its record.
    fn global(&self, ctx: &RequestContext, name: &str) -> Result<(Vec<String>, Value), CloudError> {
        let (account, _) = scope(ctx);
        let record = self
            .global_tables()
            .get(&ctx.sandbox, &format!("{account}/{name}"))
            .ok_or_else(|| global_not_found(name))?;
        let regions = record["regions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            // A deleted table has left.
            .filter(|r| {
                self.generic
                    .engine()
                    .get(&ctx.sandbox, "table", &format!("{account}/{r}/{name}"))
                    .is_some_and(|t| t.body["GlobalTableVersion"] == OLD_VERSION)
            })
            .map(str::to_string)
            .collect();
        Ok((regions, record))
    }

    /// Links `table` into the group `regions`, which it is the last of.
    fn join(
        &self,
        ctx: &RequestContext,
        table: Table,
        regions: &[String],
    ) -> Result<(), CloudError> {
        let (account, _) = scope(ctx);
        let first = format!("{account}/{}/{}", regions[0], table.name);
        let mut body = table.record.body.clone();
        body["GlobalTableVersion"] = json!(OLD_VERSION);
        body["_Replicas"] = json!(regions);
        let id = table.record.id.clone();
        self.save(ctx, table.record, body)?;
        if first != id {
            self.items
                .link(&ctx.sandbox, &first, &id)
                .map_err(|e| invalid(e.message))?;
        }
        self.set_regions(ctx, &id, regions)
    }

    fn describe_global(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let (regions, record) = self.global(ctx, name)?;
        let replicas: Vec<Value> = regions
            .iter()
            .map(|r| json!({"RegionName": r, "ReplicaStatus": "ACTIVE"}))
            .collect();
        Ok(json!({
            "GlobalTableName": name,
            "GlobalTableArn": record["arn"],
            "ReplicationGroup": replicas,
            "CreationDateTime": record["created"],
            "GlobalTableStatus": "ACTIVE",
        }))
    }

    pub(crate) fn global_table_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let _tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let (account, _) = scope(ctx);
        let name = body["GlobalTableName"].as_str().unwrap_or_default();
        let key = format!("{account}/{name}");
        let region_of = |v: &Value| v["RegionName"].as_str().unwrap_or_default().to_string();
        let exists = |code: &str, msg: String| err(ErrorKind::Conflict, code, msg);
        Ok(match op {
            "CreateGlobalTable" => {
                if self.global(ctx, name).is_ok_and(|(r, _)| !r.is_empty()) {
                    return Err(exists(
                        "GlobalTableAlreadyExistsException",
                        format!("Global table {name} already exists"),
                    ));
                }
                let mut regions: Vec<String> = body["ReplicationGroup"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(region_of)
                    .collect();
                regions.dedup();
                if name.is_empty() || regions.is_empty() {
                    return Err(invalid("GlobalTableName and ReplicationGroup are required"));
                }
                let tables = regions
                    .iter()
                    .map(|r| self.member(ctx, name, r))
                    .collect::<Result<Vec<_>, _>>()?;
                for (i, table) in tables.into_iter().enumerate() {
                    self.join(ctx, table, &regions[..=i])?;
                }
                let record = json!({
                    "regions": regions,
                    "arn": format!("arn:aws:dynamodb::{account}:global-table/{name}"),
                    "created": self.host.clock.now().unix_timestamp(),
                });
                self.global_tables().put(&ctx.sandbox, &key, &record)?;
                json!({"GlobalTableDescription": self.describe_global(ctx, name)?})
            }
            "DescribeGlobalTable" => {
                json!({"GlobalTableDescription": self.describe_global(ctx, name)?})
            }
            "UpdateGlobalTable" => {
                let (mut regions, mut record) = self.global(ctx, name)?;
                let updates = body["ReplicaUpdates"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if updates.is_empty() {
                    return Err(invalid("ReplicaUpdates is required"));
                }
                // Every entry is checked before any is applied.
                let mut planned = regions.clone();
                for u in &updates {
                    if let Some(c) = u.get("Create") {
                        let region = region_of(c);
                        if planned.contains(&region) {
                            return Err(exists(
                                "ReplicaAlreadyExistsException",
                                format!("The replica in {region} already exists"),
                            ));
                        }
                        self.member(ctx, name, &region)?;
                        planned.push(region);
                    } else if let Some(d) = u.get("Delete") {
                        let region = region_of(d);
                        if !planned.contains(&region) {
                            return Err(exists(
                                "ReplicaNotFoundException",
                                format!("There is no replica in {region}"),
                            ));
                        }
                        planned.retain(|r| *r != region);
                    } else {
                        return Err(invalid("ReplicaUpdates must name Create or Delete"));
                    }
                }
                for u in &updates {
                    if let Some(c) = u.get("Create") {
                        let region = region_of(c);
                        let table = self.member(ctx, name, &region)?;
                        regions.push(region);
                        self.join(ctx, table, &regions)?;
                    } else if let Some(d) = u.get("Delete") {
                        let region = region_of(d);
                        let id = format!("{account}/{region}/{name}");
                        self.leave_group(ctx, &id, &regions)?;
                        if let Some(rec) = self.generic.engine().get(&ctx.sandbox, "table", &id) {
                            let mut b = rec.body.clone();
                            if let Some(o) = b.as_object_mut() {
                                o.remove("_Replicas");
                                o.remove("GlobalTableVersion");
                            }
                            self.save(ctx, rec, b)?;
                        }
                        regions.retain(|r| *r != region);
                    }
                }
                record["regions"] = json!(regions);
                self.global_tables().put(&ctx.sandbox, &key, &record)?;
                json!({"GlobalTableDescription": self.describe_global(ctx, name)?})
            }
            "ListGlobalTables" => {
                let after = body["ExclusiveStartGlobalTableName"]
                    .as_str()
                    .unwrap_or_default();
                let wanted = body["RegionName"].as_str();
                let mut names: Vec<String> = self
                    .global_tables()
                    .list(&ctx.sandbox, &format!("{account}/"))
                    .into_iter()
                    .filter_map(|(k, _)| k.split_once('/').map(|(_, n)| n.to_string()))
                    .filter(|n| n.as_str() > after)
                    .collect();
                names.sort();
                let limit = body["Limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
                let mut all = Vec::new();
                for n in names {
                    let (regions, _) = self.global(ctx, &n)?;
                    if regions.is_empty() || wanted.is_some_and(|w| !regions.iter().any(|r| r == w))
                    {
                        continue;
                    }
                    let group: Vec<Value> =
                        regions.iter().map(|r| json!({"RegionName": r})).collect();
                    all.push(json!({"GlobalTableName": n, "ReplicationGroup": group}));
                }
                let more = all.len() > limit;
                all.truncate(limit);
                let mut out = json!({ "GlobalTables": all });
                if more {
                    out["LastEvaluatedGlobalTableName"] =
                        out["GlobalTables"][limit - 1]["GlobalTableName"].clone();
                }
                out
            }
            _ => return Err(CloudError::not_implemented("dynamodb", op)),
        })
    }

    /// Whether a table belongs to a 2017.11.29 global table, which shares no settings and
    /// takes no `ReplicaUpdates`.
    pub(crate) fn old_global(body: &Value) -> bool {
        body["GlobalTableVersion"] == OLD_VERSION
    }

    pub(crate) fn group_version(body: &Value) -> &'static str {
        match Self::old_global(body) {
            true => OLD_VERSION,
            false => VERSION,
        }
    }
}

/// A change as DynamoDB writes it to a Kinesis stream.
fn kinesis_record(table: &Table, id: &str, destination: &Value, c: &ChangeRecord) -> Value {
    let region = id.split('/').nth(1).unwrap_or_default();
    let image = c.new.as_ref().or(c.old.as_ref());
    let keys: Map<String, Value> = table
        .key_names()
        .into_iter()
        .filter_map(|n| Some((n.to_string(), image?.get(n)?.clone())))
        .collect();
    let precision = destination["ApproximateCreationDateTimePrecision"]
        .as_str()
        .unwrap_or("MILLISECOND");
    let nanos = c.at.unix_timestamp_nanos();
    let at = match precision {
        "MICROSECOND" => nanos / 1_000,
        _ => nanos / 1_000_000,
    };
    let partition = mcle_cloud_aws::md5::hex(Value::Object(keys.clone()).to_string().as_bytes());
    let mut change = json!({
        "ApproximateCreationDateTime": at as i64,
        "ApproximateCreationDateTimePrecision": precision,
        "Keys": keys,
        "SizeBytes": image.map_or(0, |i| i.to_string().len()),
    });
    if let Some(n) = &c.new {
        change["NewImage"] = n.clone();
    }
    if let Some(o) = &c.old {
        change["OldImage"] = o.clone();
    }
    let mut record = json!({
        "awsRegion": region,
        "eventID": format!("{partition}-{}", c.seq),
        "eventName": match c.kind {
            ChangeKind::Insert => "INSERT",
            ChangeKind::Modify => "MODIFY",
            ChangeKind::Remove => "REMOVE",
        },
        "recordFormat": "application/json",
        "tableName": table.name,
        "dynamodb": change,
        "eventSource": "aws:dynamodb",
    });
    if c.expired {
        record["userIdentity"] =
            json!({"type": "Service", "principalId": "dynamodb.amazonaws.com"});
    }
    json!({"Data": B64.encode(record.to_string()), "PartitionKey": partition})
}
