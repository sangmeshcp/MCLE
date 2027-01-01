//! Enhanced fan-out reads, stream settings added since 2024 and account settings.

use crate::{epoch, err, invalid, Kinesis, Req, TURN};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_aws::eventstream;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext, Store};
use serde_json::{json, Value};
use std::time::Duration;

/// A billing commitment cannot end before a day has passed.
const COMMITMENT: f64 = 86_400.0;

/// The sequence number a subscription resumes from: the position just before `offset`,
/// whether it is used with `AT_` or `AFTER_SEQUENCE_NUMBER`.
fn continuation(shard: u32, offset: u64) -> String {
    format!("49{shard:010}{offset:020}{:023}1", 0)
}

pub(crate) fn is_continuation(sequence: &str) -> bool {
    sequence.ends_with('1')
}

impl Kinesis {
    /// Answers with the records there are now and ends the stream; the caller subscribes again
    /// from `ContinuationSequenceNumber`. Waits up to a second when there is nothing yet.
    pub(crate) async fn subscribe(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut tries = 0;
        let event = loop {
            let event = {
                let _turn = TURN
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                self.shard_event(&Req::new(ctx, &input.body))?
            };
            let empty = event["Records"].as_array().is_none_or(Vec::is_empty)
                && event["ChildShards"].is_null();
            if !empty || tries == 10 {
                break event;
            }
            tries += 1;
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let mut out = Vec::new();
        eventstream::event(&mut out, "initial-response", &json!({}));
        eventstream::event(&mut out, "SubscribeToShardEvent", &event);
        Ok(OpOutput {
            status: 200,
            headers: Vec::new(),
            body: Body::Bytes {
                content_type: eventstream::CONTENT_TYPE.into(),
                data: out.into(),
            },
        })
    }

    fn shard_event(&self, r: &Req) -> Result<Value, CloudError> {
        let consumer = r.str("ConsumerARN").unwrap_or_default();
        let name = r.stream()?;
        let (cfg, parts) = self.meta(r, &name)?;
        let registered = consumer
            .split_once("/consumer/")
            .and_then(|(_, c)| c.split(':').next())
            .is_some_and(|c| cfg.meta["consumers"].get(c).is_some());
        if !registered {
            return Err(err(
                ErrorKind::NotFound,
                "ResourceNotFoundException",
                format!("Consumer {consumer} not found."),
            ));
        }
        let shard = r.str("ShardId").unwrap_or_default();
        let from = &r.body["StartingPosition"];
        let kind = from["Type"].as_str().unwrap_or_default();
        let sequence = from["SequenceNumber"].as_str().unwrap_or_default();
        let mut ask = json!({
            "StreamName": name, "ShardId": shard, "ShardIteratorType": kind,
            "StartingSequenceNumber": sequence,
        });
        if !from["Timestamp"].is_null() {
            ask["Timestamp"] = from["Timestamp"].clone();
        }
        let inner = Req::new(r.ctx, &ask);
        let iterator = self.iterator(&inner)?;
        let read = json!({"ShardIterator": iterator["ShardIterator"]});
        let batch = self.get_records(&Req::new(r.ctx, &read))?;
        let index = Self::shard_index(&parts, shard).unwrap_or(0);
        let records = batch["Records"].as_array().cloned().unwrap_or_default();
        let mut event = json!({
            "Records": records,
            "MillisBehindLatest": batch["MillisBehindLatest"],
        });
        if let Some(children) = batch.get("ChildShards") {
            event["ChildShards"] = children.clone();
        } else {
            // The offset the next read starts at is in the iterator.
            let next = batch["NextShardIterator"]
                .as_str()
                .and_then(|i| B64.decode(i).ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v[2].as_u64())
                .unwrap_or(0);
            event["ContinuationSequenceNumber"] = json!(continuation(index, next));
        }
        Ok(event)
    }

    fn settings(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), "kinesis-account-settings")
    }

    pub(crate) fn extra(&self, r: &Req, op: &str) -> Result<Value, CloudError> {
        let key = format!("{}/{}", r.account, r.region);
        let sb = &r.ctx.sandbox;
        let now = epoch(self.host.clock.now());
        let stored = || {
            let mut c = self
                .settings()
                .get(sb, &key)
                .unwrap_or_else(|| json!({"Status": "DISABLED"}));
            // A commitment asked to end does so once its minimum time has passed.
            let ends = c["EarliestAllowedEndAt"].as_f64().unwrap_or(0.0);
            if c["Status"] == "ENABLED_UNTIL_EARLIEST_ALLOWED_END" && now >= ends {
                c["Status"] = json!("DISABLED");
                c["EndedAt"] = json!(ends);
            }
            c
        };
        Ok(match op {
            "DescribeAccountSettings" => {
                json!({"MinimumThroughputBillingCommitment": stored()})
            }
            "UpdateAccountSettings" => {
                let mut c = stored();
                match r.body["MinimumThroughputBillingCommitment"]["Status"].as_str() {
                    Some("ENABLED") => {
                        if c["Status"] == "DISABLED" {
                            c = json!({"Status": "ENABLED", "StartedAt": now,
                                       "EarliestAllowedEndAt": now + COMMITMENT});
                        } else {
                            c["Status"] = json!("ENABLED");
                        }
                    }
                    Some("DISABLED") => {
                        if c["Status"] != "DISABLED" {
                            let ends = c["EarliestAllowedEndAt"].as_f64().unwrap_or(now);
                            if now < ends {
                                c["Status"] = json!("ENABLED_UNTIL_EARLIEST_ALLOWED_END");
                            } else {
                                c["Status"] = json!("DISABLED");
                                c["EndedAt"] = json!(now);
                            }
                        }
                    }
                    _ => return Err(invalid("Status must be ENABLED or DISABLED")),
                }
                self.settings().put(sb, &key, &c)?;
                json!({"MinimumThroughputBillingCommitment": c})
            }
            "UpdateMaxRecordSize" => {
                let name = r.stream()?;
                let size = r.body["MaxRecordSizeInKiB"]
                    .as_u64()
                    .filter(|s| (1024..=10240).contains(s))
                    .ok_or_else(|| invalid("MaxRecordSizeInKiB must be 1024 to 10240"))?;
                self.set_meta(r, &name, |m| {
                    m.insert("max_record_kib".into(), json!(size));
                })?;
                json!({})
            }
            "UpdateStreamWarmThroughput" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                if cfg.meta["mode"] != "ON_DEMAND" {
                    return Err(invalid("Warm throughput applies to on-demand streams only"));
                }
                let target = r.body["WarmThroughputMiBps"]
                    .as_u64()
                    .ok_or_else(|| invalid("WarmThroughputMiBps is required"))?;
                self.set_meta(r, &name, |m| {
                    m.insert("warm".into(), json!(target));
                })?;
                json!({
                    "StreamName": name, "StreamARN": r.arn(&name),
                    "WarmThroughput": {"TargetMiBps": target, "CurrentMiBps": target},
                })
            }
            "UpdateStreamRecordDistributionStrategy" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                if cfg.meta["mode"] != "ON_DEMAND" {
                    return Err(invalid(
                        "The record distribution strategy applies to on-demand streams only",
                    ));
                }
                let strategy = r.body["RecordDistributionStrategy"]
                    .as_str()
                    .filter(|s| matches!(*s, "AUTO" | "USER_PARTITION_KEY"))
                    .ok_or_else(|| invalid("Unknown RecordDistributionStrategy"))?
                    .to_string();
                self.set_meta(r, &name, |m| {
                    m.insert("distribution".into(), json!(strategy));
                })?;
                json!({})
            }
            _ => return Err(CloudError::not_implemented("kinesis", op)),
        })
    }
}
