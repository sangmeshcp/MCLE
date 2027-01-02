#![forbid(unsafe_code)]

//! Data Firehose. Records wait in state until the stream's buffering hints are met on the MCLE
//! clock; `deliver.rs` then writes them to S3 as the destination's role.

#[path = "../gen/mod.rs"]
pub mod gen;

mod deliver;
mod spec;

use base64::Engine as _;
use mcle_engine_log::LogEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spec::S3;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const MAX_STREAMS: usize = 500;
const MAX_RECORD: usize = 1000 * 1024;
const MAX_BATCH: usize = 4 * 1024 * 1024;
/// What one stream holds while its destination refuses writes.
pub(crate) const MAX_BUFFERED: u64 = 256 * 1024 * 1024;
const DESTINATION_ID: &str = "destinationId-000000000001";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Stream {
    pub arn: String,
    pub name: String,
    /// The Kinesis stream and the role that reads it.
    pub source: Option<(String, String)>,
    pub s3: S3,
    pub tags: BTreeMap<String, String>,
    pub created_ms: i64,
    pub modified_ms: i64,
    pub version: u64,
    /// `(KeyType, KeyARN)` while server-side encryption is on.
    #[serde(default)]
    pub encryption: Option<(String, Option<String>)>,
}

/// What a stream holds and has read; the records themselves are stored one by one.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Buffer {
    pub bytes: u64,
    pub count: u64,
    pub next: u64,
    pub oldest_ms: i64,
    pub failures: u32,
    pub retry_at_ms: i64,
    /// The last sequence number read of each source shard.
    pub shards: BTreeMap<String, String>,
    /// The source's write position when it was last read to the end.
    pub drained: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub id: String,
    pub data: String,
    pub arrived_ms: i64,
}

pub struct Firehose {
    pub(crate) host: Host,
    pub(crate) streams: Store<Stream>,
    pub(crate) buffers: Store<Buffer>,
    pub(crate) records: Store<Record>,
    pub(crate) logs: LogEngine,
    lock: Mutex<()>,
    pub(crate) runner: deliver::Runner,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new(Firehose {
        host: host.clone(),
        streams: Store::new(host.state.clone(), "firehose-streams"),
        buffers: Store::new(host.state.clone(), "firehose-buffers"),
        records: Store::new(host.state.clone(), "firehose-records"),
        logs: LogEngine::new(host),
        lock: Mutex::new(()),
        runner: deliver::Runner::default(),
    })))
}

struct Service(Arc<Firehose>);

#[async_trait::async_trait]
impl ServiceFacade for Service {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.0.restart(sandboxes);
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
        let s = &self.0;
        let b = &input.body;
        let out = match meta.name {
            "CreateDeliveryStream" => s.create(ctx, b).await,
            "UpdateDestination" => s.update(ctx, b).await,
            "DescribeDeliveryStream" => s.describe(ctx, b),
            "DeleteDeliveryStream" => s.delete(ctx, b),
            "ListDeliveryStreams" => s.list(ctx, b),
            "PutRecord" => s.put_one(ctx, b),
            "PutRecordBatch" => s.put_batch(ctx, b),
            "TagDeliveryStream" => s.tag(ctx, b),
            "StartDeliveryStreamEncryption" => s.encrypt(ctx, b, true),
            "StopDeliveryStreamEncryption" => s.encrypt(ctx, b, false),
            "UntagDeliveryStream" => s.untag(ctx, b),
            "ListTagsForDeliveryStream" => s.list_tags(ctx, b),
            name => Err(CloudError::not_implemented("firehose", name)),
        }?;
        s.watch(&ctx.sandbox);
        Ok(OpOutput::json(out))
    }
}

fn encryption_view(s: &Stream) -> Value {
    let Some((kind, arn)) = &s.encryption else {
        return json!({"Status": "DISABLED"});
    };
    let mut out = json!({"Status": "ENABLED", "KeyType": kind});
    if let Some(arn) = arn {
        out["KeyARN"] = json!(arn);
    }
    out
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidArgumentException")
}

fn missing(name: &str, account: &str) -> CloudError {
    CloudError::not_found(format!(
        "Firehose {name} under account {account} not found."
    ))
    .with_code("ResourceNotFoundException")
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

pub(crate) fn key(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = location(ctx);
    format!("{account}/{region}/{name}")
}

fn add_tags(tags: &mut BTreeMap<String, String>, list: &Value) -> Result<(), CloudError> {
    for t in list.as_array().into_iter().flatten() {
        let k = t["Key"].as_str().unwrap_or_default();
        let v = t["Value"].as_str().unwrap_or_default();
        if !(1..=128).contains(&k.len()) || v.len() > 256 {
            return Err(invalid("invalid tag"));
        }
        tags.insert(k.into(), v.into());
    }
    if tags.len() > 50 {
        return Err(invalid("a delivery stream can have at most 50 tags"));
    }
    Ok(())
}

/// The S3 configuration member of a create or update, whichever of the two forms it uses.
fn configuration<'a>(b: &'a Value, suffix: &str) -> Option<&'a Value> {
    [
        format!("ExtendedS3Destination{suffix}"),
        format!("S3Destination{suffix}"),
    ]
    .iter()
    .map(|m| &b[m.as_str()])
    .find(|v| !v.is_null())
}

impl Firehose {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn now_ms(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    fn load(&self, ctx: &RequestContext, b: &Value) -> Result<(String, Stream), CloudError> {
        let name = b["DeliveryStreamName"].as_str().unwrap_or_default();
        let k = key(ctx, name);
        let stream = self
            .streams
            .get(&ctx.sandbox, &k)
            .ok_or_else(|| missing(name, &location(ctx).0))?;
        Ok((k, stream))
    }

    /// Asks whether the caller may hand over every role the stream runs as.
    async fn pass_roles(
        &self,
        ctx: &RequestContext,
        source: Option<&(String, String)>,
        s3: &S3,
    ) -> Result<(), CloudError> {
        let mut roles = vec![s3.role.clone()];
        roles.extend(source.map(|s| s.1.clone()));
        roles.extend(s3.transform().map(|t| t.role));
        roles.sort();
        roles.dedup();
        for role in roles {
            mcle_cloud_aws::targets::pass_role(&self.host, ctx, &role, "firehose.amazonaws.com")
                .await?;
        }
        Ok(())
    }

    async fn create(
        self: &Arc<Self>,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = b["DeliveryStreamName"].as_str().unwrap_or_default();
        let valid = (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
        if !valid {
            return Err(invalid(
                "DeliveryStreamName must be 1 to 64 letters, digits, '-', '_' or '.'",
            ));
        }
        for (member, v) in b.as_object().into_iter().flatten() {
            let known = [
                "DeliveryStreamName",
                "DeliveryStreamType",
                "KinesisStreamSourceConfiguration",
                "S3DestinationConfiguration",
                "ExtendedS3DestinationConfiguration",
                "Tags",
            ];
            if !v.is_null() && !known.contains(&member.as_str()) {
                return Err(invalid(format!("MCLE does not support {member}")));
            }
        }
        let source = match (
            b["DeliveryStreamType"].as_str().unwrap_or("DirectPut"),
            &b["KinesisStreamSourceConfiguration"],
        ) {
            ("DirectPut", Value::Null) => None,
            ("KinesisStreamAsSource", c) => {
                let arn = c["KinesisStreamARN"].as_str().unwrap_or_default();
                let role = c["RoleARN"].as_str().unwrap_or_default();
                if !arn.starts_with("arn:aws:kinesis:") || !arn.contains(":stream/") {
                    return Err(invalid("KinesisStreamARN must be the ARN of a stream"));
                }
                Some((arn.to_string(), role.to_string()))
            }
            _ => return Err(invalid("MCLE supports DirectPut and KinesisStreamAsSource")),
        };
        let config = configuration(b, "Configuration")
            .ok_or_else(|| invalid("MCLE delivers to S3 only: give an S3 destination"))?;
        let s3 = spec::destination(config, None)?;
        self.pass_roles(ctx, source.as_ref(), &s3).await?;
        if let Some((arn, _)) = &source {
            if self.source_watermark(&ctx.sandbox, arn).is_none() {
                return Err(invalid(format!("The source {arn} does not exist")));
            }
        }
        let (account, region) = location(ctx);
        let now = self.now_ms();
        let mut stream = Stream {
            arn: format!("arn:aws:firehose:{region}:{account}:deliverystream/{name}"),
            name: name.into(),
            source,
            s3,
            tags: BTreeMap::new(),
            created_ms: now,
            modified_ms: now,
            version: 1,
            encryption: None,
        };
        add_tags(&mut stream.tags, &b["Tags"])?;
        let _guard = self.lock();
        let k = key(ctx, name);
        if self.streams.get(&ctx.sandbox, &k).is_some() {
            return Err(CloudError::conflict(format!(
                "Firehose {name} under accountId {account} already exists"
            ))
            .with_code("ResourceInUseException"));
        }
        if self.streams.list(&ctx.sandbox, "").len() >= MAX_STREAMS {
            return Err(invalid("too many delivery streams").with_code("LimitExceededException"));
        }
        self.streams.put(&ctx.sandbox, &k, &stream)?;
        Ok(json!({"DeliveryStreamARN": stream.arn}))
    }

    async fn update(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (k, mut stream) = self.load(ctx, b)?;
        let current = stream.version.to_string();
        if b["CurrentDeliveryStreamVersionId"] != current.as_str() {
            return Err(CloudError::conflict(format!(
                "The current version of {} is {current}",
                stream.name
            ))
            .with_code("ConcurrentModificationException"));
        }
        if b["DestinationId"] != DESTINATION_ID {
            return Err(invalid("unknown DestinationId"));
        }
        let config = configuration(b, "Update")
            .ok_or_else(|| invalid("MCLE updates S3 destinations only"))?;
        // An update names the bucket and role as a create does.
        stream.s3 = spec::destination(config, Some(&stream.s3))?;
        self.pass_roles(ctx, stream.source.as_ref(), &stream.s3)
            .await?;
        stream.version += 1;
        stream.modified_ms = self.now_ms();
        let _guard = self.lock();
        if self
            .streams
            .get(&ctx.sandbox, &k)
            .is_none_or(|s| s.version.to_string() != current)
        {
            return Err(CloudError::conflict("the delivery stream changed")
                .with_code("ConcurrentModificationException"));
        }
        self.streams.put(&ctx.sandbox, &k, &stream)?;
        Ok(json!({}))
    }

    fn describe(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (_, s) = self.load(ctx, b)?;
        let seconds = |ms: i64| ms as f64 / 1000.0;
        let mut out = json!({
            "DeliveryStreamName": s.name,
            "DeliveryStreamARN": s.arn,
            "DeliveryStreamStatus": "ACTIVE",
            "DeliveryStreamType": if s.source.is_some() { "KinesisStreamAsSource" } else { "DirectPut" },
            "VersionId": s.version.to_string(),
            "CreateTimestamp": seconds(s.created_ms),
            "LastUpdateTimestamp": seconds(s.modified_ms),
            "DeliveryStreamEncryptionConfiguration": encryption_view(&s),
            "Destinations": [{
                "DestinationId": DESTINATION_ID,
                "S3DestinationDescription": s.s3.describe(false),
                "ExtendedS3DestinationDescription": s.s3.describe(true),
            }],
            "HasMoreDestinations": false,
        });
        if let Some((arn, role)) = &s.source {
            out["Source"] = json!({"KinesisStreamSourceDescription": {
                "KinesisStreamARN": arn,
                "RoleARN": role,
                "DeliveryStartTimestamp": seconds(s.created_ms),
            }});
        }
        Ok(json!({"DeliveryStreamDescription": out}))
    }

    fn delete(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, _) = self.load(ctx, b)?;
        self.streams.delete(&ctx.sandbox, &k);
        self.buffers.delete(&ctx.sandbox, &k);
        for (record, _) in self.records.list(&ctx.sandbox, &format!("{k}/")) {
            self.records.delete(&ctx.sandbox, &record);
        }
        Ok(json!({}))
    }

    fn list(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let limit = match &b["Limit"] {
            Value::Null => 10,
            v => v
                .as_u64()
                .filter(|n| (1..=10_000).contains(n))
                .ok_or_else(|| invalid("Limit must be between 1 and 10000"))?
                as usize,
        };
        let after = b["ExclusiveStartDeliveryStreamName"]
            .as_str()
            .unwrap_or_default();
        let kind = b["DeliveryStreamType"].as_str();
        let mut names = self
            .streams
            .list(&ctx.sandbox, &key(ctx, ""))
            .into_iter()
            .filter(|(_, s)| {
                s.name.as_str() > after
                    && kind.is_none_or(|k| (k == "KinesisStreamAsSource") == s.source.is_some())
            })
            .map(|(_, s)| s.name);
        let page: Vec<String> = names.by_ref().take(limit).collect();
        Ok(json!({
            "DeliveryStreamNames": page,
            "HasMoreDeliveryStreams": names.next().is_some(),
        }))
    }

    /// Adds records to a stream's buffer. The caller holds the lock.
    pub(crate) fn append(
        &self,
        sb: &SandboxId,
        k: &str,
        buffer: &mut Buffer,
        data: &[String],
        arrived_ms: i64,
    ) -> Result<Vec<String>, CloudError> {
        let mut ids = Vec::new();
        for data in data {
            let record = Record {
                id: format!("{:020}{}", buffer.next, self.host.ids.hex(20)),
                data: data.clone(),
                arrived_ms,
            };
            self.records
                .put(sb, &format!("{k}/{:020}", buffer.next), &record)?;
            if buffer.count == 0 {
                buffer.oldest_ms = arrived_ms;
            }
            buffer.count += 1;
            buffer.bytes += data.len() as u64 / 4 * 3;
            buffer.next += 1;
            ids.push(record.id);
        }
        Ok(ids)
    }

    fn put(
        &self,
        ctx: &RequestContext,
        b: &Value,
        records: &[&Value],
    ) -> Result<Vec<String>, CloudError> {
        let mut total = 0;
        let mut data = Vec::with_capacity(records.len());
        for r in records {
            let text = r["Data"]
                .as_str()
                .ok_or_else(|| invalid("Data is required"))?;
            let bytes = B64
                .decode(text)
                .map_err(|_| invalid("Data is not base64"))?;
            if bytes.len() > MAX_RECORD {
                return Err(invalid("a record is larger than 1,000 KiB"));
            }
            total += bytes.len();
            data.push(text.to_string());
        }
        if total > MAX_BATCH {
            return Err(invalid("a batch is larger than 4 MiB"));
        }
        let _guard = self.lock();
        let (k, stream) = self.load(ctx, b)?;
        if stream.source.is_some() {
            return Err(invalid(format!(
                "{} reads from a Kinesis stream; put records into that stream",
                stream.name
            )));
        }
        let mut buffer = self.buffers.get(&ctx.sandbox, &k).unwrap_or_default();
        if buffer.bytes + total as u64 > MAX_BUFFERED {
            return Err(
                CloudError::invalid("the stream's buffer is full: check its destination")
                    .with_code("ServiceUnavailableException"),
            );
        }
        let ids = self.append(&ctx.sandbox, &k, &mut buffer, &data, self.now_ms())?;
        self.buffers.put(&ctx.sandbox, &k, &buffer)?;
        Ok(ids)
    }

    fn put_one(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let ids = self.put(ctx, b, &[&b["Record"]])?;
        Ok(json!({"RecordId": ids.first(), "Encrypted": false}))
    }

    fn put_batch(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let records: Vec<&Value> = b["Records"].as_array().into_iter().flatten().collect();
        if records.is_empty() || records.len() > 500 {
            return Err(invalid("Records must hold 1 to 500 records"));
        }
        let ids = self.put(ctx, b, &records)?;
        let responses: Vec<Value> = ids.iter().map(|id| json!({"RecordId": id})).collect();
        Ok(json!({"FailedPutCount": 0, "Encrypted": false, "RequestResponses": responses}))
    }

    /// `Start`/`StopDeliveryStreamEncryption`. Records are not kept on a disk to encrypt, so
    /// the setting is only reported.
    fn encrypt(&self, ctx: &RequestContext, b: &Value, on: bool) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, mut s) = self.load(ctx, b)?;
        if s.source.is_some() {
            return Err(invalid(
                "Encryption applies to delivery streams of type DirectPut only",
            ));
        }
        s.encryption = None;
        if on {
            let given = &b["DeliveryStreamEncryptionConfigurationInput"];
            let kind = given["KeyType"].as_str().unwrap_or("AWS_OWNED_CMK");
            let arn = given["KeyARN"].as_str().map(str::to_string);
            let fits = match kind {
                "AWS_OWNED_CMK" => arn.is_none(),
                "CUSTOMER_MANAGED_CMK" => arn.as_deref().is_some_and(|a| a.contains(":key/")),
                _ => false,
            };
            if !fits {
                return Err(invalid(
                    "KeyType must be AWS_OWNED_CMK, or CUSTOMER_MANAGED_CMK with a KeyARN",
                ));
            }
            s.encryption = Some((kind.into(), arn));
        }
        self.streams.put(&ctx.sandbox, &k, &s)?;
        Ok(json!({}))
    }

    fn tag(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, mut s) = self.load(ctx, b)?;
        add_tags(&mut s.tags, &b["Tags"])?;
        self.streams.put(&ctx.sandbox, &k, &s)?;
        Ok(json!({}))
    }

    fn untag(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, mut s) = self.load(ctx, b)?;
        for t in b["TagKeys"].as_array().into_iter().flatten() {
            s.tags.remove(t.as_str().unwrap_or_default());
        }
        self.streams.put(&ctx.sandbox, &k, &s)?;
        Ok(json!({}))
    }

    fn list_tags(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (_, s) = self.load(ctx, b)?;
        let limit = b["Limit"].as_u64().unwrap_or(50).clamp(1, 50) as usize;
        let after = b["ExclusiveStartTagKey"].as_str().unwrap_or_default();
        let mut tags = s.tags.iter().filter(|(k, _)| k.as_str() > after);
        let page: Vec<Value> = tags
            .by_ref()
            .take(limit)
            .map(|(k, v)| json!({"Key": k, "Value": v}))
            .collect();
        Ok(json!({"Tags": page, "HasMoreTags": tags.next().is_some()}))
    }
}
