//! Reading a Kinesis stream as a role, for the services that consume one.

use crate::targets::{self, As, Call};
use mcle_sdk::{CloudError, Host};
use serde_json::{json, Value};

fn name(arn: &str) -> &str {
    arn.split_once(":stream/").map_or(arn, |(_, n)| n)
}

async fn call(
    host: &Host,
    who: As<'_>,
    arn: &str,
    op: &str,
    body: Value,
) -> Result<Value, CloudError> {
    targets::invoke(host, who, arn, Call::new("kinesis", op, body))
        .await
        .map(|o| targets::response_json(&o))
}

/// The shard ids of a stream.
pub async fn shards<'a>(
    host: &Host,
    who: &(dyn Fn() -> As<'a> + Sync),
    arn: &str,
) -> Result<Vec<String>, CloudError> {
    let body = json!({"StreamName": name(arn)});
    let listed = call(host, who(), arn, "ListShards", body).await?;
    Ok(listed["Shards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["ShardId"].as_str().map(str::to_string))
        .collect())
}

/// Records of one shard after a sequence number, or else from a time or its start.
pub async fn records<'a>(
    host: &Host,
    who: &(dyn Fn() -> As<'a> + Sync),
    arn: &str,
    shard: &str,
    after: Option<&str>,
    since_ms: Option<i64>,
    limit: usize,
) -> Result<Vec<Value>, CloudError> {
    let mut request = json!({"StreamName": name(arn), "ShardId": shard});
    match (after, since_ms) {
        (Some(seq), _) => {
            request["ShardIteratorType"] = json!("AFTER_SEQUENCE_NUMBER");
            request["StartingSequenceNumber"] = json!(seq);
        }
        (None, Some(since)) => {
            request["ShardIteratorType"] = json!("AT_TIMESTAMP");
            request["Timestamp"] = json!(since as f64 / 1000.0);
        }
        (None, None) => request["ShardIteratorType"] = json!("TRIM_HORIZON"),
    }
    let iterator = call(host, who(), arn, "GetShardIterator", request).await?;
    let request = json!({"ShardIterator": iterator["ShardIterator"], "Limit": limit});
    let mut out = call(host, who(), arn, "GetRecords", request).await?;
    Ok(match out["Records"].take() {
        Value::Array(records) => records,
        _ => Vec::new(),
    })
}
