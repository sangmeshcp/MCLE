#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_engine_kvdoc::{ChangeKind, ChangeRecord, KvdocEngine};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Each table's stream has one shard; its records are the kvdoc engine's change records.
pub struct Streams {
    tables: CrudEngine,
    items: KvdocEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Streams {
        tables: CrudEngine::new(host),
        items: KvdocEngine::new(host),
    })
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "ValidationException", msg)
}

fn not_found(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::NotFound, "ResourceNotFoundException", msg)
}

fn seq(n: u64) -> String {
    format!("{n:021}")
}

/// A table's current or past stream.
struct Stream {
    arn: String,
    label: String,
    table: CrudRecord,
    /// The table's current stream, and enabled.
    enabled: bool,
}

impl Stream {
    fn view(&self) -> &str {
        self.table.body["StreamSpecification"]["StreamViewType"]
            .as_str()
            .unwrap_or("NEW_AND_OLD_IMAGES")
    }

    fn shard(&self) -> String {
        let digits: String = self.label.chars().filter(char::is_ascii_digit).collect();
        format!("shardId-00000001-{digits:0>8}")
    }
}

impl Streams {
    fn table_records(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let prefix = format!("{account}/{region}/");
        self.tables
            .list(&ctx.sandbox, "table", "")
            .into_iter()
            .filter(|r| r.id.starts_with(&prefix))
            .collect()
    }

    fn stream(&self, ctx: &RequestContext, arn: &str) -> Result<Stream, CloudError> {
        let missing = || {
            not_found(format!(
                "Requested resource not found: Stream: {arn} not found"
            ))
        };
        let (table_arn, label) = arn.split_once("/stream/").ok_or_else(missing)?;
        let table = self
            .table_records(ctx)
            .into_iter()
            .find(|r| r.body["TableArn"] == table_arn)
            .ok_or_else(missing)?;
        if !table.body["LatestStreamArn"]
            .as_str()
            .is_some_and(|a| a.starts_with(table_arn))
        {
            return Err(missing());
        }
        let enabled = table.body["LatestStreamArn"] == arn
            && table.body["StreamSpecification"]["StreamEnabled"] == true;
        Ok(Stream {
            arn: arn.to_string(),
            label: label.to_string(),
            table,
            enabled,
        })
    }

    fn key_names(table: &CrudRecord) -> Vec<String> {
        table.body["KeySchema"]
            .as_array()
            .map(|a| {
                let mut v: Vec<(String, String)> = a
                    .iter()
                    .filter_map(|k| {
                        Some((
                            k["KeyType"].as_str()?.to_string(),
                            k["AttributeName"].as_str()?.to_string(),
                        ))
                    })
                    .collect();
                v.sort();
                v.into_iter().map(|(_, n)| n).collect()
            })
            .unwrap_or_default()
    }

    fn record(&self, ctx: &RequestContext, s: &Stream, c: &ChangeRecord) -> Value {
        let (_, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => (String::new(), "us-east-1".into()),
        };
        let names = Self::key_names(&s.table);
        let image = c.new.as_ref().or(c.old.as_ref());
        let keys: serde_json::Map<String, Value> = names
            .iter()
            .filter_map(|n| Some((n.clone(), image?.get(n)?.clone())))
            .collect();
        let view = s.view();
        let mut d = json!({
            "ApproximateCreationDateTime": c.at.unix_timestamp(),
            "Keys": keys,
            "SequenceNumber": seq(c.seq),
            "SizeBytes": serde_json::to_vec(&image).map(|v| v.len()).unwrap_or(0),
            "StreamViewType": view,
        });
        if matches!(view, "NEW_IMAGE" | "NEW_AND_OLD_IMAGES") {
            if let Some(n) = &c.new {
                d["NewImage"] = n.clone();
            }
        }
        if matches!(view, "OLD_IMAGE" | "NEW_AND_OLD_IMAGES") {
            if let Some(o) = &c.old {
                d["OldImage"] = o.clone();
            }
        }
        let mut r = json!({
            "eventID": format!("{:032x}", c.seq),
            "eventName": match c.kind {
                ChangeKind::Insert => "INSERT",
                ChangeKind::Modify => "MODIFY",
                ChangeKind::Remove => "REMOVE",
            },
            "eventVersion": "1.1",
            "eventSource": "aws:dynamodb",
            "awsRegion": region,
            "dynamodb": d,
        });
        if c.expired {
            r["userIdentity"] = json!({"Type": "Service", "PrincipalId": "dynamodb.amazonaws.com"});
        }
        r
    }

    fn iterator(arn: &str, after: u64) -> String {
        B64.encode(format!("{arn}|{after}"))
    }

    fn handle(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        match op {
            "ListStreams" => {
                let mut streams: Vec<Value> = self
                    .table_records(ctx)
                    .into_iter()
                    .filter(|r| {
                        b["TableName"]
                            .as_str()
                            .is_none_or(|t| r.body["TableName"] == t)
                    })
                    .filter_map(|r| {
                        Some(json!({
                            "StreamArn": r.body["LatestStreamArn"].as_str()?,
                            "TableName": r.body["TableName"],
                            "StreamLabel": r.body["LatestStreamLabel"],
                        }))
                    })
                    .collect();
                streams.sort_by(|a, b| a["StreamArn"].as_str().cmp(&b["StreamArn"].as_str()));
                if let Some(start) = b["ExclusiveStartStreamArn"].as_str() {
                    streams.retain(|s| s["StreamArn"].as_str().is_some_and(|a| a > start));
                }
                let limit = b["Limit"].as_u64().unwrap_or(100) as usize;
                let more = streams.len() > limit;
                streams.truncate(limit);
                let mut out = json!({"Streams": streams});
                if more {
                    out["LastEvaluatedStreamArn"] = streams[limit - 1]["StreamArn"].clone();
                }
                Ok(out)
            }
            "DescribeStream" => {
                let s = self.stream(ctx, b["StreamArn"].as_str().unwrap_or_default())?;
                let mut range = json!({});
                if let Some((first, last)) = self.items.stream_bounds(sb, &s.table.id) {
                    range["StartingSequenceNumber"] = json!(seq(first));
                    if !s.enabled {
                        range["EndingSequenceNumber"] = json!(seq(last));
                    }
                } else {
                    range["StartingSequenceNumber"] = json!(seq(1));
                }
                Ok(json!({"StreamDescription": {
                    "StreamArn": s.arn,
                    "StreamLabel": s.label,
                    "StreamStatus": if s.enabled { "ENABLED" } else { "DISABLED" },
                    "StreamViewType": s.view(),
                    "CreationRequestDateTime": s.table.updated.unix_timestamp(),
                    "TableName": s.table.body["TableName"],
                    "KeySchema": s.table.body["KeySchema"],
                    "Shards": [{"ShardId": s.shard(), "SequenceNumberRange": range}],
                }}))
            }
            "GetShardIterator" => {
                let s = self.stream(ctx, b["StreamArn"].as_str().unwrap_or_default())?;
                if b["ShardId"] != s.shard() {
                    return Err(not_found(
                        "Requested resource not found: Shard does not exist",
                    ));
                }
                let n = |k: &str| -> Result<u64, CloudError> {
                    b[k].as_str()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| invalid("SequenceNumber is required for this iterator type"))
                };
                let after = match b["ShardIteratorType"].as_str().unwrap_or_default() {
                    "TRIM_HORIZON" => 0,
                    "LATEST" => self
                        .items
                        .stream_bounds(sb, &s.table.id)
                        .map_or(0, |(_, l)| l),
                    "AT_SEQUENCE_NUMBER" => n("SequenceNumber")?.saturating_sub(1),
                    "AFTER_SEQUENCE_NUMBER" => n("SequenceNumber")?,
                    t => return Err(invalid(format!("Invalid ShardIteratorType: {t}"))),
                };
                Ok(json!({"ShardIterator": Self::iterator(&s.arn, after)}))
            }
            "GetRecords" => {
                let bad = || invalid("Invalid ShardIterator");
                let raw = B64
                    .decode(b["ShardIterator"].as_str().unwrap_or_default())
                    .map_err(|_| bad())?;
                let raw = String::from_utf8(raw).map_err(|_| bad())?;
                let (arn, after) = raw.rsplit_once('|').ok_or_else(bad)?;
                let after: u64 = after.parse().map_err(|_| bad())?;
                let s = self.stream(ctx, arn)?;
                let limit = b["Limit"].as_u64().unwrap_or(1000).clamp(1, 1000) as usize;
                // Changes captured only for a Kinesis destination are not the stream's.
                let after = after.max(s.table.body["_StreamStart"].as_u64().unwrap_or(0));
                let end = s.table.body["_StreamEnd"].as_u64().unwrap_or(u64::MAX);
                let mut changes = self.items.changes(sb, &s.table.id, after, limit);
                changes.retain(|c| c.seq <= end);
                let next = changes.last().map_or(after, |c| c.seq);
                let records: Vec<Value> = changes.iter().map(|c| self.record(ctx, &s, c)).collect();
                let mut out = json!({"Records": records});
                if s.enabled || !changes.is_empty() {
                    out["NextShardIterator"] = json!(Self::iterator(&s.arn, next));
                }
                Ok(out)
            }
            _ => Err(CloudError::not_implemented("dynamodbstreams", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Streams {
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
        Ok(OpOutput::json(self.handle(ctx, meta.name, &input.body)?))
    }
}
