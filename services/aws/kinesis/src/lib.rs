#![forbid(unsafe_code)]

mod extras;
#[path = "../gen/mod.rs"]
pub mod gen;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_engine_log::{Config, LogEngine, LogError, NewRecord, Partition};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::OffsetDateTime;

/// Streams are logs in the log engine keyed `kinesis/{account}/{region}/{name}`; shards are
/// its partitions, with their ids and hash key ranges in the partition metadata.
pub struct Kinesis {
    logs: LogEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Kinesis {
        logs: LogEngine::new(host),
        host: host.clone(),
    })
}

const MAX_HASH: u128 = u128::MAX;
const ITERATOR_TTL: i64 = 300;
const MAX_RECORD: usize = 1024 * 1024;

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg.into()).with_code(code)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidArgumentException", msg)
}

fn in_use(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::Conflict, "ResourceInUseException", msg)
}

fn epoch(t: OffsetDateTime) -> f64 {
    t.unix_timestamp_nanos() as f64 / 1e9
}

/// A 56-digit sequence number that orders records within a shard and names its offset.
fn seq(p: u32, offset: u64) -> String {
    format!("49{p:010}{offset:020}{:024}", 0)
}

fn parse_seq(s: &str) -> Option<(u32, u64)> {
    if s.len() != 56 || !s.starts_with("49") || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((s[2..12].parse().ok()?, s[12..32].parse().ok()?))
}

fn hash_key(partition_key: &str) -> u128 {
    u128::from_str_radix(&mcle_cloud_aws::md5::hex(partition_key.as_bytes()), 16).unwrap_or(0)
}

fn shard_id(n: u32) -> String {
    format!("shardId-{n:012}")
}

fn shard_meta(
    id: u32,
    start: u128,
    end: u128,
    parent: Option<&str>,
    adjacent: Option<&str>,
) -> Value {
    json!({"id": shard_id(id), "start": start.to_string(), "end": end.to_string(),
           "parent": parent, "adjacent": adjacent})
}

/// `n` shards splitting the hash key space evenly.
fn even(first_id: u32, n: u32) -> Vec<Value> {
    let width = MAX_HASH / u128::from(n);
    (0..n)
        .map(|i| {
            let start = width * u128::from(i);
            let end = if i + 1 == n {
                MAX_HASH
            } else {
                start + width - 1
            };
            shard_meta(first_id + i, start, end, None, None)
        })
        .collect()
}

fn range(p: &Partition) -> (u128, u128) {
    let get = |k: &str| p.meta[k].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
    (get("start"), get("end"))
}

fn shard_json(i: usize, p: &Partition) -> Value {
    let mut s = json!({
        "ShardId": p.meta["id"],
        "HashKeyRange": {"StartingHashKey": p.meta["start"], "EndingHashKey": p.meta["end"]},
        "SequenceNumberRange": {"StartingSequenceNumber": seq(i as u32, 0)},
    });
    if p.closed {
        s["SequenceNumberRange"]["EndingSequenceNumber"] = json!(seq(i as u32, p.next.max(1) - 1));
    }
    for (k, w) in [
        ("parent", "ParentShardId"),
        ("adjacent", "AdjacentParentShardId"),
    ] {
        if let Some(v) = p.meta[k].as_str() {
            s[w] = json!(v);
        }
    }
    s
}

struct Req<'a> {
    ctx: &'a RequestContext,
    body: &'a Value,
    account: String,
    region: String,
}

impl<'a> Req<'a> {
    fn new(ctx: &'a RequestContext, body: &'a Value) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".to_string(), "us-east-1".to_string()),
        };
        Req {
            ctx,
            body,
            account,
            region,
        }
    }

    fn str(&self, k: &str) -> Option<&str> {
        self.body[k].as_str().filter(|s| !s.is_empty())
    }

    /// `stream`, for operations that must not take another region's or account's ARN.
    fn local_stream(&self) -> Result<String, CloudError> {
        let name = self.stream()?;
        if self
            .str("ResourceARN")
            .is_some_and(|a| mcle_cloud_aws::foreign_arn(&self.ctx.scope, a))
        {
            return Err(Kinesis::not_found(self, &name));
        }
        Ok(name)
    }

    /// The stream a request names by `StreamName` or `StreamARN`.
    fn stream(&self) -> Result<String, CloudError> {
        if let Some(arn) = self.str("StreamARN") {
            return arn
                .rsplit_once(":stream/")
                .map(|(_, n)| n.split('/').next().unwrap_or(n).to_string())
                .ok_or_else(|| invalid(format!("Invalid StreamARN {arn}")));
        }
        if let Some(arn) = self.str("ConsumerARN") {
            if let Some((_, rest)) = arn.split_once(":stream/") {
                return Ok(rest.split('/').next().unwrap_or(rest).to_string());
            }
        }
        if let Some(arn) = self.str("ResourceARN") {
            if let Some((_, rest)) = arn.split_once(":stream/") {
                return Ok(rest.split('/').next().unwrap_or(rest).to_string());
            }
        }
        self.str("StreamName")
            .map(str::to_string)
            .ok_or_else(|| invalid("Either StreamName or StreamARN should be provided."))
    }

    fn key(&self, name: &str) -> String {
        format!("kinesis/{}/{}/{name}", self.account, self.region)
    }

    fn arn(&self, name: &str) -> String {
        format!(
            "arn:aws:kinesis:{}:{}:stream/{name}",
            self.region, self.account
        )
    }
}

impl Kinesis {
    fn not_found(r: &Req, name: &str) -> CloudError {
        err(
            ErrorKind::NotFound,
            "ResourceNotFoundException",
            format!("Stream {name} under account {} not found.", r.account),
        )
    }

    fn log_err(r: &Req, name: &str, e: LogError) -> CloudError {
        match e {
            LogError::NoSuchLog => Self::not_found(r, name),
            LogError::NoSuchPartition => err(
                ErrorKind::NotFound,
                "ResourceNotFoundException",
                format!("Shard does not exist in stream {name}."),
            ),
            LogError::Closed => invalid("The shard is closed."),
            LogError::OffsetOutOfRange { .. } => invalid("The sequence number is out of range."),
            LogError::Store(m) => CloudError::internal(m),
        }
    }

    fn meta(&self, r: &Req, name: &str) -> Result<(Config, Vec<Partition>), CloudError> {
        let key = r.key(name);
        let cfg = self
            .logs
            .config(&r.ctx.sandbox, &key)
            .ok_or_else(|| Self::not_found(r, name))?;
        let parts = self
            .logs
            .partitions(&r.ctx.sandbox, &key)
            .map_err(|e| Self::log_err(r, name, e))?;
        Ok((cfg, parts))
    }

    fn set_meta(
        &self,
        r: &Req,
        name: &str,
        f: impl FnOnce(&mut Map<String, Value>),
    ) -> Result<Config, CloudError> {
        self.logs
            .configure(&r.ctx.sandbox, &r.key(name), |c| {
                if !c.meta.is_object() {
                    c.meta = json!({});
                }
                if let Some(m) = c.meta.as_object_mut() {
                    f(m);
                }
            })
            .map_err(|e| Self::log_err(r, name, e))
    }

    fn shard_index(parts: &[Partition], id: &str) -> Option<u32> {
        parts
            .iter()
            .position(|p| p.meta["id"] == id)
            .map(|i| i as u32)
    }

    fn create(&self, r: &Req) -> Result<Value, CloudError> {
        let name = r
            .str("StreamName")
            .ok_or_else(|| invalid("StreamName is required"))?;
        if name.len() > 128
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
        {
            return Err(invalid(format!("Invalid stream name {name}")));
        }
        let mode = r.body["StreamModeDetails"]["StreamMode"]
            .as_str()
            .unwrap_or("PROVISIONED");
        let shards = match (mode, r.body["ShardCount"].as_u64()) {
            ("ON_DEMAND", _) => 4,
            (_, Some(n)) if (1..=500).contains(&n) => n as u32,
            (_, Some(n)) => return Err(invalid(format!("ShardCount {n} is out of range"))),
            (_, None) => return Err(invalid("ShardCount is required for PROVISIONED streams")),
        };
        let tags = r.body["Tags"].as_object().cloned().unwrap_or_default();
        let mut cfg = Config {
            retention: Some(24 * 3600),
            meta: json!({
                "mode": mode, "created": epoch(self.host.clock.now()), "tags": tags,
                "encryption": "NONE", "metrics": [], "next_shard": shards, "consumers": {},
            }),
        };
        if let Some(size) = r.body["MaxRecordSizeInKiB"].as_u64() {
            if !(1024..=10240).contains(&size) {
                return Err(invalid("MaxRecordSizeInKiB must be 1024 to 10240"));
            }
            cfg.meta["max_record_kib"] = json!(size);
        }
        if let Some(warm) = r.body["WarmThroughputMiBps"].as_u64() {
            if mode != "ON_DEMAND" {
                return Err(invalid("Warm throughput applies to on-demand streams only"));
            }
            cfg.meta["warm"] = json!(warm);
        }
        if !self
            .logs
            .create(&r.ctx.sandbox, &r.key(name), even(0, shards), cfg)
            .map_err(|e| Self::log_err(r, name, e))?
        {
            return Err(in_use(format!(
                "Stream {name} under account {} already exists.",
                r.account
            )));
        }
        Ok(json!({}))
    }

    fn summary(r: &Req, name: &str, cfg: &Config) -> Value {
        json!({
            "StreamName": name, "StreamARN": r.arn(name), "StreamStatus": "ACTIVE",
            "StreamModeDetails": {"StreamMode": cfg.meta["mode"]},
            "StreamCreationTimestamp": cfg.meta["created"],
        })
    }

    fn describe(&self, r: &Req, summary_only: bool) -> Result<Value, CloudError> {
        let name = r.stream()?;
        let (cfg, parts) = self.meta(r, &name)?;
        let mut d = Self::summary(r, &name, &cfg);
        d["RetentionPeriodHours"] = json!(cfg.retention.unwrap_or(0) / 3600);
        if summary_only {
            d["MaxRecordSizeInKiB"] = json!(cfg.meta["max_record_kib"].as_u64().unwrap_or(1024));
            if let Some(warm) = cfg.meta["warm"].as_u64() {
                d["WarmThroughput"] = json!({"TargetMiBps": warm, "CurrentMiBps": warm});
            }
            if let Some(s) = cfg.meta["distribution"].as_str() {
                d["RecordDistributionStrategy"] = json!(s);
            }
        }
        d["EncryptionType"] = cfg.meta["encryption"].clone();
        if let Some(k) = cfg.meta["key"].as_str() {
            d["KeyId"] = json!(k);
        }
        d["EnhancedMonitoring"] = json!([{"ShardLevelMetrics": cfg.meta["metrics"]}]);
        if summary_only {
            d["OpenShardCount"] = json!(parts.iter().filter(|p| !p.closed).count());
            d["ConsumerCount"] = json!(cfg.meta["consumers"].as_object().map_or(0, Map::len));
            return Ok(json!({ "StreamDescriptionSummary": d }));
        }
        let start = r.str("ExclusiveStartShardId");
        let limit = r.body["Limit"].as_u64().unwrap_or(100) as usize;
        let all: Vec<Value> = parts
            .iter()
            .enumerate()
            .map(|(i, p)| shard_json(i, p))
            .filter(|s| start.is_none_or(|x| s["ShardId"].as_str().is_some_and(|id| id > x)))
            .collect();
        d["HasMoreShards"] = json!(all.len() > limit);
        d["Shards"] = json!(all.into_iter().take(limit).collect::<Vec<_>>());
        Ok(json!({ "StreamDescription": d }))
    }

    fn list_streams(&self, r: &Req) -> Value {
        let prefix = format!("kinesis/{}/{}/", r.account, r.region);
        let start = r
            .str("NextToken")
            .and_then(|t| B64.decode(t).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .or_else(|| r.str("ExclusiveStartStreamName").map(str::to_string));
        let limit = r.body["Limit"].as_u64().unwrap_or(100) as usize;
        let all: Vec<(String, Config)> = self
            .logs
            .list(&r.ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, c)| (k[prefix.len()..].to_string(), c))
            .filter(|(n, _)| start.as_deref().is_none_or(|s| n.as_str() > s))
            .collect();
        let more = all.len() > limit;
        let page: Vec<_> = all.into_iter().take(limit).collect();
        let mut out = json!({
            "StreamNames": page.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            "HasMoreStreams": more,
            "StreamSummaries": page.iter().map(|(n, c)| Self::summary(r, n, c)).collect::<Vec<_>>(),
        });
        if more {
            if let Some((n, _)) = page.last() {
                out["NextToken"] = json!(B64.encode(n));
            }
        }
        out
    }

    fn list_shards(&self, r: &Req) -> Result<Value, CloudError> {
        let token = r.str("NextToken").map(|t| {
            let raw = B64
                .decode(t)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            let (stream, after) = raw.split_once('|').unwrap_or((&raw, ""));
            (stream.to_string(), after.to_string())
        });
        let name = match &token {
            Some((s, _)) => s.clone(),
            None => r.stream()?,
        };
        let (_, parts) = self.meta(r, &name)?;
        let after = token
            .as_ref()
            .map(|(_, a)| a.clone())
            .or_else(|| r.str("ExclusiveStartShardId").map(str::to_string));
        let filter = r.body["ShardFilter"]["Type"].as_str();
        let limit = r.body["MaxResults"].as_u64().unwrap_or(1000) as usize;
        let all: Vec<Value> = parts
            .iter()
            .enumerate()
            .filter(|(_, p)| !matches!(filter, Some("AT_LATEST")) || !p.closed)
            .map(|(i, p)| shard_json(i, p))
            .filter(|s| {
                after
                    .as_deref()
                    .is_none_or(|a| s["ShardId"].as_str().is_some_and(|id| id > a))
            })
            .collect();
        let more = all.len() > limit;
        let page: Vec<Value> = all.into_iter().take(limit).collect();
        let mut out = json!({ "Shards": page });
        if more {
            if let Some(last) = out["Shards"].as_array().and_then(|a| a.last()) {
                let t = format!("{name}|{}", last["ShardId"].as_str().unwrap_or_default());
                out["NextToken"] = json!(B64.encode(t));
            }
        }
        Ok(out)
    }

    /// The open shard whose hash key range holds `hash`.
    fn route(parts: &[Partition], hash: u128) -> Option<u32> {
        parts
            .iter()
            .position(|p| {
                let (s, e) = range(p);
                !p.closed && s <= hash && hash <= e
            })
            .map(|i| i as u32)
    }

    fn put(
        &self,
        r: &Req,
        name: &str,
        parts: &[Partition],
        rec: &Value,
    ) -> Result<Value, CloudError> {
        let pk = rec["PartitionKey"].as_str().unwrap_or_default();
        if pk.is_empty() || pk.len() > 256 {
            return Err(invalid("PartitionKey must be 1 to 256 characters long"));
        }
        let data = B64
            .decode(rec["Data"].as_str().unwrap_or_default())
            .map_err(|_| invalid("Data is not valid base64"))?;
        let cfg = self.meta(r, name)?.0;
        let max = cfg.meta["max_record_kib"]
            .as_u64()
            .map_or(MAX_RECORD, |k| k as usize * 1024);
        if data.len() + pk.len() > max {
            return Err(invalid(format!(
                "Record size exceeds the maximum of {} KiB",
                max / 1024
            )));
        }
        let hash = match rec["ExplicitHashKey"].as_str() {
            Some(h) => h
                .parse::<u128>()
                .map_err(|_| invalid(format!("Invalid ExplicitHashKey {h}")))?,
            None => hash_key(pk),
        };
        let p = match cfg.meta["distribution"].as_str() {
            // Evenly, whatever the key: to the open shard holding the fewest records.
            Some("AUTO") => parts
                .iter()
                .enumerate()
                .filter(|(_, p)| !p.closed)
                .map(|(i, _)| i as u32)
                .min_by_key(|i| {
                    self.logs
                        .partitions(&r.ctx.sandbox, &r.key(name))
                        .ok()
                        .and_then(|now| now.get(*i as usize).map(|p| p.next))
                        .unwrap_or(0)
                }),
            _ => Self::route(parts, hash),
        }
        .ok_or_else(|| invalid("No open shard covers the hash key"))?;
        let (offsets, _) = self
            .logs
            .append(
                &r.ctx.sandbox,
                &r.key(name),
                p,
                vec![NewRecord {
                    value: data,
                    meta: json!({ "pk": pk }),
                    ..Default::default()
                }],
            )
            .map_err(|e| Self::log_err(r, name, e))?;
        Ok(json!({
            "ShardId": shard_id_of(parts, p),
            "SequenceNumber": seq(p, offsets[0]),
        }))
    }

    fn iterator(&self, r: &Req) -> Result<Value, CloudError> {
        let name = r.stream()?;
        let (_, parts) = self.meta(r, &name)?;
        let sid = r.str("ShardId").unwrap_or_default();
        let p = Self::shard_index(&parts, sid).ok_or_else(|| {
            err(
                ErrorKind::NotFound,
                "ResourceNotFoundException",
                format!(
                    "Shard {sid} in stream {name} under account {} does not exist",
                    r.account
                ),
            )
        })?;
        let part = &parts[p as usize];
        let at_seq = |after: bool| -> Result<u64, CloudError> {
            let s = r.str("StartingSequenceNumber").unwrap_or_default();
            let after = after && !extras::is_continuation(s);
            let (sp, o) = parse_seq(s)
                .filter(|(sp, _)| *sp == p)
                .ok_or_else(|| invalid(format!("StartingSequenceNumber {s} used in GetShardIterator on shard {sid} in stream {name} under account {} is invalid.", r.account)))?;
            let _ = sp;
            Ok(if after { o + 1 } else { o })
        };
        let offset = match r.str("ShardIteratorType").unwrap_or_default() {
            "TRIM_HORIZON" => part.start,
            "LATEST" => part.next,
            "AT_SEQUENCE_NUMBER" => at_seq(false)?,
            "AFTER_SEQUENCE_NUMBER" => at_seq(true)?,
            "AT_TIMESTAMP" => {
                let ts = r.body["Timestamp"]
                    .as_f64()
                    .ok_or_else(|| invalid("Timestamp is required for AT_TIMESTAMP"))?;
                let at = OffsetDateTime::from_unix_timestamp_nanos((ts * 1e9) as i128)
                    .map_err(|_| invalid("Invalid Timestamp"))?;
                self.logs
                    .offset_at(&r.ctx.sandbox, &r.key(&name), p, at)
                    .map_err(|e| Self::log_err(r, &name, e))?
            }
            t => return Err(invalid(format!("Invalid ShardIteratorType {t}"))),
        };
        Ok(json!({"ShardIterator": self.encode_iterator(&name, p, offset)}))
    }

    fn encode_iterator(&self, name: &str, p: u32, offset: u64) -> String {
        let exp = self.host.clock.now().unix_timestamp() + ITERATOR_TTL;
        B64.encode(json!([name, p, offset, exp]).to_string())
    }

    fn get_records(&self, r: &Req) -> Result<Value, CloudError> {
        let it = r.str("ShardIterator").unwrap_or_default();
        let bad = || invalid(format!("Invalid ShardIterator {it}"));
        let v: Value = B64
            .decode(it)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(bad)?;
        let (name, p, offset, exp) = (
            v[0].as_str().ok_or_else(bad)?.to_string(),
            v[1].as_u64().ok_or_else(bad)? as u32,
            v[2].as_u64().ok_or_else(bad)?,
            v[3].as_i64().ok_or_else(bad)?,
        );
        if self.host.clock.now().unix_timestamp() > exp {
            return Err(err(
                ErrorKind::InvalidArgument,
                "ExpiredIteratorException",
                format!("Iterator expired. The iterator was created at time {} while right now it is {}.", exp - ITERATOR_TTL, self.host.clock.now().unix_timestamp()),
            ));
        }
        let limit = r.body["Limit"].as_u64().unwrap_or(10_000).clamp(1, 10_000) as usize;
        let (_, parts) = self.meta(r, &name)?;
        let part = parts.get(p as usize).ok_or_else(bad)?;
        let from = offset.clamp(part.start, part.next);
        let batch = self
            .logs
            .read(&r.ctx.sandbox, &r.key(&name), p, from, limit)
            .map_err(|e| Self::log_err(r, &name, e))?;
        let records: Vec<Value> = batch
            .records
            .iter()
            .map(|x| {
                json!({
                    "SequenceNumber": seq(p, x.offset),
                    "ApproximateArrivalTimestamp": epoch(x.time),
                    "Data": B64.encode(&x.value),
                    "PartitionKey": x.meta["pk"],
                })
            })
            .collect();
        let behind = match (batch.records.last(), batch.latest_time) {
            (Some(last), Some(latest)) if batch.next < batch.high_watermark => {
                ((latest - last.time).whole_milliseconds()).max(0) as u64
            }
            _ => 0,
        };
        let mut out = json!({"Records": records, "MillisBehindLatest": behind});
        if part.closed && batch.next >= part.next {
            let id = part.meta["id"].as_str().unwrap_or_default();
            let children: Vec<Value> = parts
                .iter()
                .enumerate()
                .filter(|(_, c)| c.meta["parent"] == id || c.meta["adjacent"] == id)
                .map(|(_, c)| {
                    let parents: Vec<&Value> = [&c.meta["parent"], &c.meta["adjacent"]]
                        .into_iter()
                        .filter(|v| v.is_string())
                        .collect();
                    json!({"ShardId": c.meta["id"], "ParentShards": parents,
                           "HashKeyRange": {"StartingHashKey": c.meta["start"], "EndingHashKey": c.meta["end"]}})
                })
                .collect();
            out["ChildShards"] = json!(children);
        } else {
            out["NextShardIterator"] = json!(self.encode_iterator(&name, p, batch.next));
        }
        Ok(out)
    }

    fn reshard(
        &self,
        r: &Req,
        name: &str,
        new: Vec<Value>,
        close: &[u32],
    ) -> Result<(), CloudError> {
        let key = r.key(name);
        for p in close {
            self.logs
                .update_partition(&r.ctx.sandbox, &key, *p, |x| x.closed = true)
                .map_err(|e| Self::log_err(r, name, e))?;
        }
        let n = new.len() as u64;
        self.logs
            .add_partitions(&r.ctx.sandbox, &key, new)
            .map_err(|e| Self::log_err(r, name, e))?;
        self.set_meta(r, name, |m| {
            let next = m["next_shard"].as_u64().unwrap_or(0) + n;
            m.insert("next_shard".into(), json!(next));
        })?;
        Ok(())
    }

    fn next_shard(cfg: &Config) -> u32 {
        cfg.meta["next_shard"].as_u64().unwrap_or(0) as u32
    }

    fn split(&self, r: &Req) -> Result<Value, CloudError> {
        let name = r.stream()?;
        let (cfg, parts) = self.meta(r, &name)?;
        let sid = r.str("ShardToSplit").unwrap_or_default();
        let p = Self::shard_index(&parts, sid)
            .filter(|p| !parts[*p as usize].closed)
            .ok_or_else(|| {
                err(
                    ErrorKind::NotFound,
                    "ResourceNotFoundException",
                    format!(
                        "Could not find shard {sid} in stream {name} under account {}.",
                        r.account
                    ),
                )
            })?;
        let (s, e) = range(&parts[p as usize]);
        let at: u128 = r
            .str("NewStartingHashKey")
            .and_then(|h| h.parse().ok())
            .filter(|h| *h > s && *h <= e)
            .ok_or_else(|| {
                invalid("NewStartingHashKey must be inside the shard's hash key range")
            })?;
        let n = Self::next_shard(&cfg);
        let new = vec![
            shard_meta(n, s, at - 1, Some(sid), None),
            shard_meta(n + 1, at, e, Some(sid), None),
        ];
        self.reshard(r, &name, new, &[p])?;
        Ok(json!({}))
    }

    fn merge(&self, r: &Req) -> Result<Value, CloudError> {
        let name = r.stream()?;
        let (cfg, parts) = self.meta(r, &name)?;
        let find = |k: &str| {
            let sid = r.str(k).unwrap_or_default();
            Self::shard_index(&parts, sid)
                .filter(|p| !parts[*p as usize].closed)
                .ok_or_else(|| {
                    err(
                        ErrorKind::NotFound,
                        "ResourceNotFoundException",
                        format!(
                            "Could not find shard {sid} in stream {name} under account {}.",
                            r.account
                        ),
                    )
                })
        };
        let (a, b) = (find("ShardToMerge")?, find("AdjacentShardToMerge")?);
        let ((sa, ea), (sb, eb)) = (range(&parts[a as usize]), range(&parts[b as usize]));
        if ea.checked_add(1) != Some(sb) && eb.checked_add(1) != Some(sa) {
            return Err(invalid("Shards are not adjacent"));
        }
        let new = vec![shard_meta(
            Self::next_shard(&cfg),
            sa.min(sb),
            ea.max(eb),
            parts[a as usize].meta["id"].as_str(),
            parts[b as usize].meta["id"].as_str(),
        )];
        self.reshard(r, &name, new, &[a, b])?;
        Ok(json!({}))
    }

    fn update_shard_count(&self, r: &Req) -> Result<Value, CloudError> {
        let name = r.stream()?;
        let (cfg, parts) = self.meta(r, &name)?;
        let target = r.body["TargetShardCount"]
            .as_u64()
            .filter(|n| (1..=10_000).contains(n))
            .ok_or_else(|| invalid("TargetShardCount is out of range"))?
            as u32;
        let open: Vec<u32> = (0..parts.len() as u32)
            .filter(|i| !parts[*i as usize].closed)
            .collect();
        let mut new = even(Self::next_shard(&cfg), target);
        for s in &mut new {
            let start: u128 = s["start"]
                .as_str()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
            s["parent"] = open
                .iter()
                .map(|i| &parts[*i as usize])
                .find(|p| {
                    let (a, b) = range(p);
                    a <= start && start <= b
                })
                .map_or(Value::Null, |p| p.meta["id"].clone());
        }
        self.reshard(r, &name, new, &open)?;
        Ok(json!({"StreamName": name, "StreamARN": r.arn(&name),
                  "CurrentShardCount": open.len(), "TargetShardCount": target}))
    }

    fn tags_list(m: &Value) -> Vec<Value> {
        m.as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| json!({"Key": k, "Value": v}))
            .collect()
    }

    fn consumer(r: &Req, name: &str, c: &Value) -> Value {
        json!({"ConsumerName": c["name"], "ConsumerStatus": "ACTIVE",
               "ConsumerARN": format!("{}/consumer/{}:{}", r.arn(name), c["name"].as_str().unwrap_or_default(), c["epoch"]),
               "ConsumerCreationTimestamp": c["created"], "StreamARN": r.arn(name)})
    }

    fn handle(&self, r: &Req, op: &str) -> Result<Value, CloudError> {
        match op {
            "CreateStream" => self.create(r),
            "DeleteStream" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                let consumers = cfg.meta["consumers"].as_object().map_or(0, Map::len);
                if consumers > 0 && r.body["EnforceConsumerDeletion"] != true {
                    return Err(in_use(format!(
                        "Stream {name} under account {} has registered consumers.",
                        r.account
                    )));
                }
                self.logs.remove(&r.ctx.sandbox, &r.key(&name));
                Ok(json!({}))
            }
            "DescribeStream" => self.describe(r, false),
            "DescribeStreamSummary" => self.describe(r, true),
            "ListStreams" => Ok(self.list_streams(r)),
            "ListShards" => self.list_shards(r),
            "PutRecord" => {
                let name = r.stream()?;
                let (cfg, parts) = self.meta(r, &name)?;
                let mut out = self.put(r, &name, &parts, r.body)?;
                out["EncryptionType"] = cfg.meta["encryption"].clone();
                Ok(out)
            }
            "PutRecords" => {
                let name = r.stream()?;
                let (cfg, parts) = self.meta(r, &name)?;
                let recs = r.body["Records"].as_array().cloned().unwrap_or_default();
                if recs.is_empty() || recs.len() > 500 {
                    return Err(invalid("Records must contain 1 to 500 entries"));
                }
                let mut out = Vec::new();
                for rec in &recs {
                    out.push(self.put(r, &name, &parts, rec)?);
                }
                Ok(
                    json!({"FailedRecordCount": 0, "Records": out, "EncryptionType": cfg.meta["encryption"]}),
                )
            }
            "GetShardIterator" => self.iterator(r),
            "GetRecords" => self.get_records(r),
            "IncreaseStreamRetentionPeriod" | "DecreaseStreamRetentionPeriod" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                let hours = r.body["RetentionPeriodHours"].as_u64().unwrap_or(0);
                let cur = cfg.retention.unwrap_or(0) / 3600;
                let up = op.starts_with("Increase");
                if !(24..=8760).contains(&hours) {
                    return Err(invalid(format!("Minimum allowed retention period is 24 hours. Maximum allowed retention period is 8760 hours. Requested retention period ({hours} hours) is out of range.")));
                }
                if (up && hours < cur) || (!up && hours > cur) {
                    return Err(invalid(format!("Requested retention period ({hours} hours) for stream {name} can not be {} existing retention period ({cur} hours).", if up { "shorter than" } else { "longer than" })));
                }
                self.logs
                    .configure(&r.ctx.sandbox, &r.key(&name), |c| {
                        c.retention = Some(hours * 3600)
                    })
                    .map_err(|e| Self::log_err(r, &name, e))?;
                Ok(json!({}))
            }
            "AddTagsToStream" | "TagResource" => {
                let name = r.local_stream()?;
                let tags = r.body["Tags"].as_object().cloned().unwrap_or_default();
                self.set_meta(r, &name, |m| {
                    let t = m.entry("tags").or_insert_with(|| json!({}));
                    for (k, v) in tags {
                        t[k] = v;
                    }
                })?;
                Ok(json!({}))
            }
            "RemoveTagsFromStream" | "UntagResource" => {
                let name = r.local_stream()?;
                let keys: Vec<String> = r.body["TagKeys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect();
                self.set_meta(r, &name, |m| {
                    if let Some(t) = m.get_mut("tags").and_then(Value::as_object_mut) {
                        for k in &keys {
                            t.remove(k);
                        }
                    }
                })?;
                Ok(json!({}))
            }
            "ListTagsForStream" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                Ok(json!({"Tags": Self::tags_list(&cfg.meta["tags"]), "HasMoreTags": false}))
            }
            "ListTagsForResource" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                Ok(json!({"Tags": Self::tags_list(&cfg.meta["tags"])}))
            }
            "SplitShard" => self.split(r),
            "MergeShards" => self.merge(r),
            "UpdateShardCount" => self.update_shard_count(r),
            "UpdateStreamMode" => {
                let name = r.stream()?;
                let mode = r.body["StreamModeDetails"]["StreamMode"].clone();
                self.set_meta(r, &name, |m| {
                    m.insert("mode".into(), mode);
                })?;
                Ok(json!({}))
            }
            "StartStreamEncryption" | "StopStreamEncryption" => {
                let name = r.stream()?;
                let start = op.starts_with("Start");
                let key = r.body["KeyId"].clone();
                self.set_meta(r, &name, |m| {
                    m.insert(
                        "encryption".into(),
                        json!(if start { "KMS" } else { "NONE" }),
                    );
                    if start {
                        m.insert("key".into(), key);
                    } else {
                        m.remove("key");
                    }
                })?;
                Ok(json!({}))
            }
            "EnableEnhancedMonitoring" | "DisableEnhancedMonitoring" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                let current: Vec<String> = cfg.meta["metrics"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let asked: Vec<String> = r.body["ShardLevelMetrics"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                const ALL: [&str; 7] = [
                    "IncomingBytes",
                    "IncomingRecords",
                    "OutgoingBytes",
                    "OutgoingRecords",
                    "WriteProvisionedThroughputExceeded",
                    "ReadProvisionedThroughputExceeded",
                    "IteratorAgeMilliseconds",
                ];
                let asked: Vec<String> = if asked.iter().any(|m| m == "ALL") {
                    ALL.iter().map(|s| s.to_string()).collect()
                } else {
                    asked
                };
                let mut desired = current.clone();
                if op.starts_with("Enable") {
                    for m in asked {
                        if !desired.contains(&m) {
                            desired.push(m);
                        }
                    }
                } else {
                    desired.retain(|m| !asked.contains(m));
                }
                let d = desired.clone();
                self.set_meta(r, &name, |m| {
                    m.insert("metrics".into(), json!(d));
                })?;
                Ok(json!({"StreamName": name, "StreamARN": r.arn(&name),
                          "CurrentShardLevelMetrics": current, "DesiredShardLevelMetrics": desired}))
            }
            "DescribeLimits" => {
                let prefix = format!("kinesis/{}/{}/", r.account, r.region);
                let all = self.logs.list(&r.ctx.sandbox, &prefix);
                let mut open = 0;
                for (k, _) in &all {
                    open += self
                        .logs
                        .partitions(&r.ctx.sandbox, k)
                        .map(|p| p.iter().filter(|x| !x.closed).count())
                        .unwrap_or(0);
                }
                let on_demand = all
                    .iter()
                    .filter(|(_, c)| c.meta["mode"] == "ON_DEMAND")
                    .count();
                Ok(json!({"ShardLimit": 500, "OpenShardCount": open,
                          "OnDemandStreamCount": on_demand, "OnDemandStreamCountLimit": 50}))
            }
            "PutResourcePolicy" | "GetResourcePolicy" | "DeleteResourcePolicy" => {
                let name = r.stream()?;
                match op {
                    "PutResourcePolicy" => {
                        let policy = r.body["Policy"].clone();
                        self.set_meta(r, &name, |m| {
                            m.insert("policy".into(), policy);
                        })?;
                        Ok(json!({}))
                    }
                    "GetResourcePolicy" => {
                        let (cfg, _) = self.meta(r, &name)?;
                        Ok(json!({"Policy": cfg.meta["policy"].as_str().unwrap_or("{}")}))
                    }
                    _ => {
                        self.set_meta(r, &name, |m| {
                            m.remove("policy");
                        })?;
                        Ok(json!({}))
                    }
                }
            }
            "RegisterStreamConsumer" => {
                let name = r.stream()?;
                let cname = r
                    .str("ConsumerName")
                    .ok_or_else(|| invalid("ConsumerName is required"))?
                    .to_string();
                let (cfg, _) = self.meta(r, &name)?;
                if cfg.meta["consumers"].get(&cname).is_some() {
                    return Err(in_use(format!(
                        "Consumer {cname} under stream {name} already exists for account {}.",
                        r.account
                    )));
                }
                let now = self.host.clock.now();
                let c =
                    json!({"name": cname, "epoch": now.unix_timestamp(), "created": epoch(now)});
                let stored = c.clone();
                self.set_meta(r, &name, |m| {
                    let cs = m.entry("consumers").or_insert_with(|| json!({}));
                    cs[cname.as_str()] = stored;
                })?;
                let mut out = Self::consumer(r, &name, &c);
                out["ConsumerStatus"] = json!("CREATING");
                Ok(json!({"Consumer": out}))
            }
            "DescribeStreamConsumer" | "DeregisterStreamConsumer" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                let cname = r
                    .str("ConsumerName")
                    .map(str::to_string)
                    .or_else(|| {
                        r.str("ConsumerARN")
                            .and_then(|a| a.split("/consumer/").nth(1))
                            .map(|s| s.split(':').next().unwrap_or(s).to_string())
                    })
                    .unwrap_or_default();
                let c = cfg.meta["consumers"].get(&cname).cloned().ok_or_else(|| {
                    err(
                        ErrorKind::NotFound,
                        "ResourceNotFoundException",
                        format!("Consumer {cname}, account {} not found.", r.account),
                    )
                })?;
                if op == "DeregisterStreamConsumer" {
                    self.set_meta(r, &name, |m| {
                        if let Some(cs) = m.get_mut("consumers").and_then(Value::as_object_mut) {
                            cs.remove(&cname);
                        }
                    })?;
                    return Ok(json!({}));
                }
                let mut d = Self::consumer(r, &name, &c);
                d["StreamARN"] = json!(r.arn(&name));
                Ok(json!({"ConsumerDescription": d}))
            }
            "ListStreamConsumers" => {
                let name = r.stream()?;
                let (cfg, _) = self.meta(r, &name)?;
                let cs: Vec<Value> = cfg.meta["consumers"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, c)| Self::consumer(r, &name, c))
                    .collect();
                Ok(json!({"Consumers": cs}))
            }
            _ => self.extra(r, op),
        }
    }
}

fn shard_id_of(parts: &[Partition], p: u32) -> Value {
    parts[p as usize].meta["id"].clone()
}

// One change at a time: a handler reads records, changes them and writes them back.
pub(crate) static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Kinesis {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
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
        if meta.name == "SubscribeToShard" {
            return self.subscribe(ctx, &input).await;
        }
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let r = Req::new(ctx, &input.body);
        Ok(OpOutput::json(self.handle(&r, meta.name)?))
    }
}

impl Inspector for Kinesis {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        self.logs
            .list(sb, "kinesis/")
            .into_iter()
            .map(|(key, _)| {
                let name = key.rsplit('/').next().unwrap_or(&key).to_string();
                Container::new(
                    Some(CloudId::AWS),
                    "kinesis",
                    ContainerKind::Stream,
                    name,
                    key,
                )
            })
            .collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        self.logs.inspect(sb, id, limit)
    }
}
