//! A pipe's source: where it has read to, whether there is anything to read, and one batch of
//! records read as the pipe's role.

use crate::{spec, Pipe, Pipes};
use base64::Engine as _;
use mcle_cloud_aws::streams;
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{CloudError, SandboxId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) use spec::Source;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
/// The most one batch holds, to keep a function's payload within its limit.
const MAX_BATCH_BYTES: usize = 6 * 1024 * 1024;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Position {
    /// The last sequence number handled of each shard.
    pub shards: BTreeMap<String, String>,
    /// Records older than this are not read from a shard with no position yet.
    pub since_ms: Option<i64>,
    /// The source's write position when it was last found empty.
    pub drained: Option<u64>,
    pub failures: u32,
    pub retry_at_ms: i64,
    /// When records started waiting for a batch to fill.
    pub waiting_since_ms: Option<i64>,
}

pub(crate) struct Item {
    /// The message id or sequence number, as a partial batch response names it.
    pub id: String,
    pub record: Value,
    pub receipt: Option<String>,
    pub shard: String,
    pub arrived_ms: i64,
}

fn arn_parts(arn: &str) -> (String, String, String) {
    let (region, account) = targets::location(arn);
    let resource = arn.splitn(6, ':').nth(5).unwrap_or_default().to_string();
    (account, region, resource)
}

impl Pipes {
    fn table_id(&self, sb: &SandboxId, stream_arn: &str) -> Option<String> {
        let table = stream_arn.split_once("/stream/")?.0;
        self.tables
            .list(sb, "table", "")
            .into_iter()
            .find(|r| r.body["TableArn"] == table)
            .map(|r| r.id)
    }

    fn queue_key(arn: &str) -> String {
        let (account, region, name) = arn_parts(arn);
        format!("sqs/{account}/{region}/{name}")
    }

    /// Where a new pipe starts reading; fails if the source is not there.
    pub(crate) fn start_position(
        &self,
        sb: &SandboxId,
        source: Source,
        pipe: &Pipe,
    ) -> Result<Position, CloudError> {
        let member = spec::source_member(source);
        let from = pipe.source_parameters[member]["StartingPosition"].as_str();
        let mut position = Position::default();
        let found = match source {
            Source::Queue => self.queues.exists(sb, &Self::queue_key(&pipe.source)),
            Source::Kinesis => {
                position.since_ms = match from {
                    Some("LATEST") => Some(pipe.created_ms),
                    Some("AT_TIMESTAMP") => pipe.source_parameters[member]
                        ["StartingPositionTimestamp"]
                        .as_f64()
                        .map(|s| (s * 1000.0) as i64),
                    _ => None,
                };
                let (account, region, resource) = arn_parts(&pipe.source);
                let name = resource.trim_start_matches("stream/");
                self.logs
                    .exists(sb, &format!("kinesis/{account}/{region}/{name}"))
            }
            Source::Dynamo => {
                let table = self.table_id(sb, &pipe.source);
                if let (Some(id), Some("LATEST")) = (&table, from) {
                    if let Some((_, last)) = self.kvdoc.stream_bounds(sb, id) {
                        position.shards.insert(String::new(), last.to_string());
                    }
                }
                table.is_some()
            }
        };
        match found {
            true => Ok(position),
            false => Err(crate::invalid(format!(
                "The source {} does not exist",
                pipe.source
            ))),
        }
    }

    /// How far the source has been written, if there may be something to read. No call is made
    /// and nothing is logged, so that an idle pipe costs little.
    pub(crate) fn waiting(
        &self,
        sb: &SandboxId,
        source: Source,
        pipe: &Pipe,
        position: &Position,
    ) -> Option<(Option<u64>, usize)> {
        let watermark = match source {
            Source::Queue => {
                let stats = self.queues.stats(sb, &Self::queue_key(&pipe.source)).ok()?;
                return (stats.visible > 0).then_some((None, stats.visible));
            }
            Source::Kinesis => {
                let (account, region, resource) = arn_parts(&pipe.source);
                let name = resource.trim_start_matches("stream/");
                let key = format!("kinesis/{account}/{region}/{name}");
                let partitions = self.logs.partitions(sb, &key).ok()?;
                partitions.iter().map(|p| p.next).sum()
            }
            Source::Dynamo => {
                let id = self.table_id(sb, &pipe.source)?;
                self.kvdoc
                    .stream_bounds(sb, &id)
                    .map_or(0, |(_, last)| last)
            }
        };
        (position.drained != Some(watermark)).then_some((Some(watermark), 0))
    }

    /// Runs one operation as the pipe's role.
    pub(crate) async fn call(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        arn: &str,
        service: &'static str,
        op: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let call = Call::new(service, op, body);
        self.send(sb, pipe, arn, call)
            .await
            .map(|o| targets::response_json(&o))
    }

    pub(crate) async fn send(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        arn: &str,
        call: Call,
    ) -> Result<mcle_sdk::OpOutput, CloudError> {
        targets::invoke(&self.host, self.who(sb, pipe), arn, call).await
    }

    fn who<'a>(&self, sb: &'a SandboxId, pipe: &Pipe) -> As<'a> {
        As {
            sandbox: sb,
            principal: targets::role_principal(&pipe.role, "pipes", &pipe.name, &pipe.arn),
            origin: targets::resource_id(&pipe.arn),
            depth: 1,
        }
    }

    fn queue_url(&self, arn: &str) -> String {
        let (account, _, name) = arn_parts(arn);
        let base = self.host.config().public_base_url;
        format!("{}/{account}/{name}", base.trim_end_matches('/'))
    }

    pub(crate) async fn read(
        &self,
        sb: &SandboxId,
        source: Source,
        pipe: &Pipe,
        position: &Position,
    ) -> Result<Vec<Item>, CloudError> {
        let own = &pipe.source_parameters[spec::source_member(source)];
        let default = if source == Source::Queue { 10 } else { 100 };
        let size = own["BatchSize"]
            .as_u64()
            .unwrap_or(default)
            .clamp(1, 10_000) as usize;
        match source {
            Source::Queue => self.read_queue(sb, pipe, size).await,
            Source::Kinesis => self.read_kinesis(sb, pipe, position, size).await,
            Source::Dynamo => self.read_dynamo(sb, pipe, position, size).await,
        }
    }

    async fn read_queue(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        size: usize,
    ) -> Result<Vec<Item>, CloudError> {
        let url = self.queue_url(&pipe.source);
        let (region, _) = targets::location(&pipe.source);
        let mut items = Vec::new();
        let mut bytes = 0;
        while items.len() < size && bytes < MAX_BATCH_BYTES {
            let body = json!({
                "QueueUrl": url,
                "MaxNumberOfMessages": (size - items.len()).min(10),
                "AttributeNames": ["All"],
                "MessageAttributeNames": ["All"],
            });
            let out = self
                .call(sb, pipe, &pipe.source, "sqs", "ReceiveMessage", body)
                .await?;
            let Some(messages) = out["Messages"].as_array().filter(|m| !m.is_empty()) else {
                break;
            };
            for m in messages {
                let id = m["MessageId"].as_str().unwrap_or_default().to_string();
                let text = m["Body"].as_str().unwrap_or_default();
                bytes += text.len();
                let attributes: serde_json::Map<String, Value> = m["MessageAttributes"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.clone(), targets::recase(v, false)))
                    .collect();
                let arrived_ms = m["Attributes"]["SentTimestamp"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default();
                items.push(Item {
                    record: json!({
                        "messageId": id,
                        "receiptHandle": m["ReceiptHandle"],
                        "body": text,
                        "attributes": m["Attributes"],
                        "messageAttributes": attributes,
                        "md5OfBody": m["MD5OfBody"],
                        "eventSource": "aws:sqs",
                        "eventSourceARN": pipe.source,
                        "awsRegion": region,
                    }),
                    id,
                    receipt: m["ReceiptHandle"].as_str().map(str::to_string),
                    shard: String::new(),
                    arrived_ms,
                });
            }
        }
        Ok(items)
    }

    async fn read_kinesis(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        position: &Position,
        size: usize,
    ) -> Result<Vec<Item>, CloudError> {
        let arn = &pipe.source;
        let (_, region, _) = arn_parts(arn);
        let who = || self.who(sb, pipe);
        for id in streams::shards(&self.host, &who, arn).await? {
            let after = position.shards.get(&id).map(String::as_str);
            let records =
                streams::records(&self.host, &who, arn, &id, after, position.since_ms, size)
                    .await?;
            let id = id.as_str();
            let mut bytes = 0;
            let items: Vec<Item> = records
                .iter()
                .take_while(|r| {
                    let fits = bytes < MAX_BATCH_BYTES;
                    bytes += r["Data"].as_str().map_or(0, str::len);
                    fits
                })
                .map(|r| {
                    let seq = r["SequenceNumber"].as_str().unwrap_or_default().to_string();
                    let arrived = r["ApproximateArrivalTimestamp"]
                        .as_f64()
                        .unwrap_or_default();
                    Item {
                        record: json!({
                            "eventSource": "aws:kinesis",
                            "eventVersion": "1.0",
                            "eventID": format!("{id}:{seq}"),
                            "eventName": "aws:kinesis:record",
                            "invokeIdentityArn": pipe.role,
                            "awsRegion": region,
                            "eventSourceARN": arn,
                            "kinesisSchemaVersion": "1.0",
                            "partitionKey": r["PartitionKey"],
                            "sequenceNumber": seq,
                            "data": r["Data"],
                            "approximateArrivalTimestamp": arrived,
                        }),
                        id: seq,
                        receipt: None,
                        shard: id.to_string(),
                        arrived_ms: (arrived * 1000.0) as i64,
                    }
                })
                .collect();
            if !items.is_empty() {
                return Ok(items);
            }
        }
        Ok(Vec::new())
    }

    async fn read_dynamo(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        position: &Position,
        size: usize,
    ) -> Result<Vec<Item>, CloudError> {
        let arn = &pipe.source;
        let described = self
            .call(
                sb,
                pipe,
                arn,
                "dynamodbstreams",
                "DescribeStream",
                json!({"StreamArn": arn}),
            )
            .await?;
        let shard = described["StreamDescription"]["Shards"][0]["ShardId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let mut request = json!({"StreamArn": arn, "ShardId": shard});
        match position.shards.get("") {
            Some(seq) => {
                request["ShardIteratorType"] = json!("AFTER_SEQUENCE_NUMBER");
                request["SequenceNumber"] = json!(seq);
            }
            None => request["ShardIteratorType"] = json!("TRIM_HORIZON"),
        }
        let iterator = self
            .call(
                sb,
                pipe,
                arn,
                "dynamodbstreams",
                "GetShardIterator",
                request,
            )
            .await?;
        let request = json!({"ShardIterator": iterator["ShardIterator"], "Limit": size.min(1000)});
        let out = self
            .call(sb, pipe, arn, "dynamodbstreams", "GetRecords", request)
            .await?;
        let mut bytes = 0;
        Ok(out["Records"]
            .as_array()
            .into_iter()
            .flatten()
            .take_while(|r| {
                let fits = bytes < MAX_BATCH_BYTES;
                bytes += r["dynamodb"]["SizeBytes"].as_u64().unwrap_or(0) as usize * 2;
                fits
            })
            .map(|r| {
                let mut record = r.clone();
                record["eventSourceARN"] = json!(arn);
                Item {
                    id: r["dynamodb"]["SequenceNumber"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    receipt: None,
                    shard: String::new(),
                    arrived_ms: r["dynamodb"]["ApproximateCreationDateTime"]
                        .as_i64()
                        .unwrap_or_default()
                        * 1000,
                    record,
                }
            })
            .collect())
    }

    /// Removes handled messages from the queue.
    pub(crate) async fn delete_messages(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        receipts: &[&str],
    ) -> Result<(), CloudError> {
        let url = self.queue_url(&pipe.source);
        for chunk in receipts.chunks(10) {
            let entries: Vec<Value> = chunk
                .iter()
                .enumerate()
                .map(|(i, r)| json!({"Id": i.to_string(), "ReceiptHandle": r}))
                .collect();
            let body = json!({"QueueUrl": url, "Entries": entries});
            self.call(sb, pipe, &pipe.source, "sqs", "DeleteMessageBatch", body)
                .await?;
        }
        Ok(())
    }

    /// The bytes a stream record carries, for filtering and templates.
    pub(crate) fn decode(data: &str) -> Value {
        B64.decode(data)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .map_or_else(|| Value::String(data.to_string()), Value::String)
    }
}
