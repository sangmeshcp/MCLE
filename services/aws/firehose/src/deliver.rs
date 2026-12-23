//! The loop that reads Kinesis sources and writes full or old buffers to S3, transforming the
//! records with a function first when the stream says so.

use crate::spec::{self, S3};
use crate::{Buffer, Firehose, Record, Stream, B64, MAX_BUFFERED};
use base64::Engine as _;
use bytes::Bytes;
use mcle_cloud_aws::streams;
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::SandboxId;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use time::OffsetDateTime;

/// Real time between looks at the buffers.
const TICK: Duration = Duration::from_millis(100);
const MAX_IN_FLIGHT: usize = 16;
/// The most one function call or one object holds.
const MAX_CALL_BYTES: usize = 5 * 1024 * 1024;
const MAX_OBJECT_BYTES: usize = 128 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Runner {
    running: Mutex<HashSet<String>>,
    busy: Mutex<HashSet<(String, String)>>,
    /// Raised when state is replaced; work started before then stops.
    generation: AtomicU64,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// A record that could not be transformed.
struct Failed {
    record: Record,
    code: &'static str,
    message: String,
}

fn datetime(ms: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

impl Firehose {
    /// The write position of a source stream, or `None` if there is no such stream.
    pub(crate) fn source_watermark(&self, sb: &SandboxId, arn: &str) -> Option<u64> {
        let (region, account) = targets::location(arn);
        let name = arn.split_once(":stream/")?.1;
        let key = format!("kinesis/{account}/{region}/{name}");
        let partitions = self.logs.partitions(sb, &key).ok()?;
        Some(partitions.iter().map(|p| p.next).sum())
    }

    fn due(&self, stream: &Stream, buffer: &Buffer, now: i64) -> bool {
        buffer.count > 0
            && buffer.retry_at_ms <= now
            && (buffer.bytes >= stream.s3.size_mb * 1024 * 1024
                || now - buffer.oldest_ms >= stream.s3.interval_s as i64 * 1000)
    }

    /// Whether the source may hold records not yet read.
    fn behind(&self, sb: &SandboxId, stream: &Stream, buffer: &Buffer) -> bool {
        stream.source.as_ref().is_some_and(|(arn, _)| {
            buffer.bytes < MAX_BUFFERED
                && buffer.drained != self.source_watermark(sb, arn)
                && buffer.retry_at_ms <= self.now_ms()
        })
    }

    /// Looks after `sb` while it has streams with something to do.
    pub(crate) fn watch(self: &Arc<Self>, sb: &SandboxId) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut running = held(&self.runner.running);
        if running.contains(&sb.0) || !self.has_work(sb) {
            return;
        }
        running.insert(sb.0.clone());
        let generation = self.runner.generation.load(Ordering::SeqCst);
        rt.spawn(poll(Arc::downgrade(self), sb.clone(), generation));
    }

    /// A stream with a source, or with records waiting.
    fn has_work(&self, sb: &SandboxId) -> bool {
        self.streams.list(sb, "").iter().any(|(k, s)| {
            s.source.is_some() || self.buffers.get(sb, k).is_some_and(|b| b.count > 0)
        })
    }

    pub(crate) fn restart(self: &Arc<Self>, sandboxes: &[SandboxId]) {
        {
            let mut running = held(&self.runner.running);
            self.runner.generation.fetch_add(1, Ordering::SeqCst);
            running.clear();
            held(&self.runner.busy).clear();
        }
        for sb in sandboxes {
            self.watch(sb);
        }
    }

    fn current(&self, generation: u64) -> bool {
        self.runner.generation.load(Ordering::SeqCst) == generation
    }

    fn ready(&self, sb: &SandboxId) -> Vec<(String, Stream)> {
        let now = self.now_ms();
        let mut out = Vec::new();
        for (key, stream) in self.streams.list(sb, "") {
            let slot = (sb.0.clone(), key.clone());
            let buffer = self.buffers.get(sb, &key).unwrap_or_default();
            if !self.due(&stream, &buffer, now) && !self.behind(sb, &stream, &buffer) {
                continue;
            }
            let mut busy = held(&self.runner.busy);
            if busy.len() >= MAX_IN_FLIGHT {
                break;
            }
            if busy.insert(slot) {
                out.push((key, stream));
            }
        }
        out
    }

    /// Changes a stream's buffer, unless the stream was deleted meanwhile.
    fn change(&self, sb: &SandboxId, key: &str, stream: &Stream, f: impl FnOnce(&mut Buffer)) {
        let _guard = self.lock();
        if self
            .streams
            .get(sb, key)
            .is_none_or(|s| s.created_ms != stream.created_ms)
        {
            return;
        }
        let mut buffer = self.buffers.get(sb, key).unwrap_or_default();
        f(&mut buffer);
        let _ = self.buffers.put(sb, key, &buffer);
    }

    fn back_off(&self, sb: &SandboxId, key: &str, stream: &Stream) {
        let now = self.now_ms();
        self.change(sb, key, stream, |b| {
            b.failures = b.failures.saturating_add(1);
            b.retry_at_ms = now + (500i64 << b.failures.min(7)).min(60_000);
        });
    }

    fn who<'a>(&self, sb: &'a SandboxId, stream: &Stream, role: &str) -> As<'a> {
        As {
            sandbox: sb,
            principal: targets::role_principal(role, "firehose", &stream.name, &stream.arn),
            origin: targets::resource_id(&stream.arn),
            depth: 1,
        }
    }

    /// Moves new records of the source into the buffer.
    async fn pull(&self, sb: &SandboxId, key: &str, stream: &Stream) -> Result<(), String> {
        let Some((arn, role)) = &stream.source else {
            return Ok(());
        };
        let Some(watermark) = self.source_watermark(sb, arn) else {
            return Err(format!("the source {arn} does not exist"));
        };
        let who = || self.who(sb, stream, role);
        let text = |e| targets::error_text(&e).1;
        let mut more = false;
        for shard in streams::shards(&self.host, &who, arn).await.map_err(text)? {
            let buffer = self.buffers.get(sb, key).unwrap_or_default();
            let after = buffer.shards.get(&shard).map(String::as_str);
            let records = streams::records(
                &self.host,
                &who,
                arn,
                &shard,
                after,
                Some(stream.created_ms),
                1000,
            )
            .await
            .map_err(text)?;
            let Some(last) = records.last().and_then(|r| r["SequenceNumber"].as_str()) else {
                continue;
            };
            more |= records.len() == 1000;
            let data: Vec<String> = records
                .iter()
                .filter_map(|r| r["Data"].as_str().map(str::to_string))
                .collect();
            let now = self.now_ms();
            let _guard = self.lock();
            if self
                .streams
                .get(sb, key)
                .is_none_or(|s| s.created_ms != stream.created_ms)
            {
                return Ok(());
            }
            let mut buffer = self.buffers.get(sb, key).unwrap_or_default();
            self.append(sb, key, &mut buffer, &data, now)
                .map_err(|e| e.message)?;
            buffer.shards.insert(shard, last.to_string());
            self.buffers.put(sb, key, &buffer).map_err(|e| e.message)?;
        }
        if !more {
            self.change(sb, key, stream, |b| b.drained = Some(watermark));
        }
        Ok(())
    }

    async fn write(
        &self,
        sb: &SandboxId,
        stream: &Stream,
        key: String,
        body: Vec<u8>,
    ) -> Result<(), String> {
        let mut call = Call::new("s3", "PutObject", Value::Null);
        call.path.push(("Bucket".into(), stream.s3.bucket().into()));
        call.path.push(("Key".into(), key));
        call.headers
            .push(("content-type".into(), "application/octet-stream".into()));
        call.raw = Bytes::from(body);
        let who = self.who(sb, stream, &stream.s3.role);
        targets::invoke(&self.host, who, &stream.arn, call)
            .await
            .map(|_| ())
            .map_err(|e| targets::error_text(&e).1)
    }

    fn object_name(&self, s3: &S3, stream: &Stream, prefix: &str, at: OffsetDateTime) -> String {
        let extension = match s3.extension.as_str() {
            "" if s3.gzip => ".gz",
            other => other,
        };
        format!(
            "{prefix}{}-{}-{:04}-{:02}-{:02}-{:02}-{:02}-{:02}-{}{extension}",
            stream.name,
            stream.version,
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second(),
            self.host.ids.uuid(),
        )
    }

    /// Runs records through the stream's function, splitting them into payloads it can take.
    async fn transform(
        &self,
        sb: &SandboxId,
        stream: &Stream,
        records: Vec<Record>,
    ) -> (Vec<(Record, Vec<u8>)>, Vec<Failed>) {
        let Some(t) = stream.s3.transform() else {
            let out = records
                .into_iter()
                .map(|r| {
                    let data = B64.decode(&r.data).unwrap_or_default();
                    (r, data)
                })
                .collect();
            return (out, Vec::new());
        };
        let (region, _) = targets::location(&stream.arn);
        let mut done = Vec::new();
        let mut failed = Vec::new();
        let mut rest = records.into_iter().peekable();
        while rest.peek().is_some() {
            let mut chunk = Vec::new();
            let mut size = 0;
            while let Some(r) = rest.next_if(|r| chunk_fits(chunk.len(), size, r.data.len())) {
                size += r.data.len();
                chunk.push(r);
            }
            let payload = json!({
                "invocationId": self.host.ids.uuid(),
                "deliveryStreamArn": stream.arn,
                "region": region,
                "records": chunk.iter().map(|r| json!({
                    "recordId": r.id,
                    "approximateArrivalTimestamp": r.arrived_ms,
                    "data": r.data,
                })).collect::<Vec<_>>(),
            });
            let mut answer = Err(String::new());
            for _ in 0..=t.retries {
                answer = self
                    .invoke_transform(sb, stream, &t.role, &t.function, &payload)
                    .await;
                if answer.is_ok() {
                    break;
                }
            }
            let answer = match answer {
                Ok(a) => a,
                Err(why) => {
                    failed.extend(chunk.into_iter().map(|record| Failed {
                        record,
                        code: "Lambda.FunctionError",
                        message: why.clone(),
                    }));
                    continue;
                }
            };
            let mut answers: std::collections::HashMap<&str, &Value> = answer["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| Some((r["recordId"].as_str()?, r)))
                .collect();
            for record in chunk {
                let out = answers.remove(record.id.as_str());
                let data = out
                    .and_then(|o| o["data"].as_str())
                    .and_then(|d| B64.decode(d).ok());
                match (out.and_then(|o| o["result"].as_str()), data) {
                    (Some("Dropped"), _) => {}
                    (Some("Ok"), Some(data)) => done.push((record, data)),
                    (result, _) => failed.push(Failed {
                        record,
                        code: "Lambda.FunctionError",
                        message: format!(
                            "the function returned {} for the record",
                            result.unwrap_or("nothing")
                        ),
                    }),
                }
            }
        }
        (done, failed)
    }

    async fn invoke_transform(
        &self,
        sb: &SandboxId,
        stream: &Stream,
        role: &str,
        function: &str,
        payload: &Value,
    ) -> Result<Value, String> {
        let who = self.who(sb, stream, role);
        let out = targets::invoke(
            &self.host,
            who,
            function,
            targets::lambda_call(function, payload),
        )
        .await
        .map_err(|e| targets::error_text(&e).1)?;
        if let Some(why) = targets::undelivered(&out) {
            return Err(why);
        }
        serde_json::from_slice(&targets::response_bytes(&out))
            .map_err(|e| format!("the function did not return JSON: {e}"))
    }

    /// Writes the buffered records and forgets them; they stay buffered if S3 refuses them.
    async fn flush(&self, sb: &SandboxId, key: &str, stream: &Stream) -> Result<(), String> {
        let mut size = 0;
        let taken: Vec<(String, Record)> = self
            .records
            .list(sb, &format!("{key}/"))
            .into_iter()
            .take_while(|(_, r)| {
                let fits = size < MAX_OBJECT_BYTES;
                size += r.data.len() / 4 * 3;
                fits
            })
            .collect();
        let Some(first) = taken.first() else {
            return Ok(());
        };
        let at = datetime(first.1.arrived_ms);
        let random = || self.host.ids.hex(11);
        let records = taken.iter().map(|(_, r)| r.clone()).collect();
        let (done, failed) = self.transform(sb, stream, records).await;
        let s3 = &stream.s3;
        if !done.is_empty() {
            let delimiter = s3.delimiter();
            let mut body = Vec::new();
            for (_, data) in &done {
                body.extend_from_slice(data);
                if delimiter {
                    body.push(b'\n');
                }
            }
            if s3.gzip {
                body = mcle_wire_gzip::gzip_stored(&body);
            }
            let prefix = spec::expand(&s3.prefix, at, None, &random)?;
            let name = self.object_name(s3, stream, &prefix, at);
            self.write(sb, stream, name, body).await?;
        }
        if !failed.is_empty() {
            let function = s3.transform().map(|t| t.function).unwrap_or_default();
            let mut body = String::new();
            for f in &failed {
                let line = json!({
                    "attemptsMade": s3.transform().map_or(0, |t| t.retries + 1),
                    "arrivalTimestamp": f.record.arrived_ms,
                    "errorCode": f.code,
                    "errorMessage": f.message,
                    "attemptEndingTimestamp": self.now_ms(),
                    "rawData": f.record.data,
                    "lambdaArn": function,
                });
                body.push_str(&line.to_string());
                body.push('\n');
            }
            let prefix = match s3.error_prefix.as_str() {
                "" => format!(
                    "{}processing-failed/{}",
                    spec::literal_part(&s3.prefix),
                    spec::expand("", at, None, &random)?
                ),
                p => spec::expand(p, at, Some("processing-failed"), &random)?,
            };
            let mut body = body.into_bytes();
            if s3.gzip {
                body = mcle_wire_gzip::gzip_stored(&body);
            }
            let name = self.object_name(s3, stream, &prefix, at);
            self.write(sb, stream, name, body).await?;
        }

        let _guard = self.lock();
        let Some(mut buffer) = self.buffers.get(sb, key) else {
            return Ok(());
        };
        for (record_key, record) in &taken {
            if self.records.delete(sb, record_key).is_some() {
                buffer.count = buffer.count.saturating_sub(1);
                buffer.bytes = buffer
                    .bytes
                    .saturating_sub(record.data.len() as u64 / 4 * 3);
            }
        }
        buffer.oldest_ms = self
            .records
            .list(sb, &format!("{key}/"))
            .first()
            .map_or(0, |(_, r)| r.arrived_ms);
        buffer.failures = 0;
        buffer.retry_at_ms = 0;
        let _ = self.buffers.put(sb, key, &buffer);
        Ok(())
    }

    async fn serve(&self, sb: &SandboxId, key: &str, stream: &Stream) {
        let buffer = self.buffers.get(sb, key).unwrap_or_default();
        let mut result = Ok(());
        if self.behind(sb, stream, &buffer) {
            result = self.pull(sb, key, stream).await;
        }
        let buffer = self.buffers.get(sb, key).unwrap_or_default();
        if result.is_ok() && self.due(stream, &buffer, self.now_ms()) {
            result = self.flush(sb, key, stream).await;
        }
        if result.is_err() {
            self.back_off(sb, key, stream);
        }
    }
}

fn chunk_fits(taken: usize, size: usize, next: usize) -> bool {
    taken == 0 || (taken < 500 && size + next <= MAX_CALL_BYTES)
}

async fn poll(service: Weak<Firehose>, sb: SandboxId, generation: u64) {
    loop {
        tokio::time::sleep(TICK).await;
        let Some(f) = service.upgrade() else {
            return;
        };
        if !f.current(generation) {
            return;
        }
        for (key, stream) in f.ready(&sb) {
            let (f, sb) = (f.clone(), sb.clone());
            tokio::spawn(async move {
                f.serve(&sb, &key, &stream).await;
                if f.current(generation) {
                    held(&f.runner.busy).remove(&(sb.0.clone(), key));
                }
            });
        }
        let mut running = held(&f.runner.running);
        if f.current(generation) && !f.has_work(&sb) {
            running.remove(&sb.0);
            return;
        }
    }
}
