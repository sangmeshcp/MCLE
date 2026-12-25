//! `google.storage.v2.Storage`. Its protos carry no HTTP rules, so each method is served here and
//! run as the JSON API operation it equals, through the `Invoker`: IAM, faults, coverage and the
//! object logic are then the REST ones (decision 0057).

use crate::convert::{
    self, bucket_name, conditions, invalid, number, refuse, text, unsupported, PRECONDITIONS,
};
use crate::objects::{received, urlencode};
use crate::{gen, Storage};
use base64::Engine as _;
use bytes::Bytes;
use mcle_cloud_gcp::hash;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CallTarget, CloudError, CloudId, InternalCall, MessageSink, MessageSource, OpOutput,
    RequestContext, ResourceId, StreamOp,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
/// `ServiceConstants.MAX_READ_CHUNK_BYTES`.
const CHUNK: usize = 2 * 1024 * 1024;
/// A resumable upload is persisted once this much has arrived.
const FLUSH: usize = 8 * 1024 * 1024;
/// Upload data held in memory by all streams together.
const BUFFERED_LIMIT: usize = 1024 * 1024 * 1024;
/// Ranges one `BidiReadObject` request may name.
const MAX_RANGES: usize = 1000;
static BUFFERED: AtomicUsize = AtomicUsize::new(0);

macro_rules! streams {
    ($($method:literal),+ $(,)?) => {
        pub(crate) static STREAMS: &[StreamOp] = &[$(StreamOp {
            method: concat!("google.storage.v2.Storage/", $method),
            op: gen::op::GRPC_DELEGATE,
        }),+];
    };
}

streams!(
    "GetBucket",
    "ListBuckets",
    "CreateBucket",
    "UpdateBucket",
    "DeleteBucket",
    "GetIamPolicy",
    "SetIamPolicy",
    "TestIamPermissions",
    "GetObject",
    "ReadObject",
    "BidiReadObject",
    "WriteObject",
    "BidiWriteObject",
    "StartResumableWrite",
    "QueryWriteStatus",
    "CancelResumableWrite",
    "ListObjects",
    "UpdateObject",
    "DeleteObject",
    "ComposeObject",
    "RewriteObject",
);

/// One JSON API request.
#[derive(Default)]
struct Rest {
    method: &'static str,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Value,
    raw: Bytes,
}

impl Rest {
    fn new(method: &'static str, path: impl Into<String>) -> Self {
        Rest {
            method,
            path: path.into(),
            ..Default::default()
        }
    }

    fn query(mut self, name: &str, value: impl Into<String>) -> Self {
        let value = value.into();
        if !value.is_empty() {
            self.query.push((name.into(), value));
        }
        self
    }

    fn with(mut self, query: Vec<(String, String)>) -> Self {
        self.query.extend(query);
        self
    }

    fn body(mut self, body: Value) -> Self {
        self.body = body;
        self
    }
}

fn bucket_path(bucket: &str) -> String {
    format!("/storage/v1/b/{}", urlencode(bucket))
}

fn object_path(bucket: &str, object: &str) -> Result<String, CloudError> {
    if object.is_empty() {
        return Err(invalid("an object name is required"));
    }
    Ok(format!("{}/o/{}", bucket_path(bucket), urlencode(object)))
}

fn session_path(bucket: &str) -> String {
    format!("/upload/storage/v1/b/{}/o", urlencode(bucket))
}

fn json_of(out: OpOutput) -> Value {
    match out.body {
        Body::Json(v) => v,
        _ => Value::Null,
    }
}

fn header<'a>(out: &'a OpOutput, name: &str) -> Option<&'a str> {
    out.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The generation a request selects; 0 is the live one.
fn generation(message: &Value) -> Result<String, CloudError> {
    Ok(match number(&message["generation"])? {
        0 => String::new(),
        g => g.to_string(),
    })
}

fn out_of_range(msg: impl Into<String>) -> CloudError {
    invalid(msg).with_code("OUT_OF_RANGE")
}

/// The bytes `[start, end)` of an object of `size` that an offset and length select. A negative
/// offset counts from the end; a zero length runs to the end.
fn range(size: usize, offset: i64, length: i64) -> Result<(usize, usize), CloudError> {
    if length < 0 {
        return Err(out_of_range("the read length must not be negative"));
    }
    let start = match usize::try_from(offset) {
        Ok(start) => start,
        Err(_) => size.saturating_sub(usize::try_from(offset.unsigned_abs()).unwrap_or(size)),
    };
    if start > size {
        return Err(out_of_range("the read offset is beyond the object's end"));
    }
    let end = match usize::try_from(length) {
        Ok(0) | Err(_) => size,
        Ok(n) => start.saturating_add(n).min(size),
    };
    Ok((start, end))
}

fn checksummed(data: &[u8]) -> Value {
    json!({"content": B64.encode(data), "crc32c": hash::crc32c(data)})
}

/// The data of one message, checked against its checksum.
fn chunk(message: &Value) -> Result<Vec<u8>, CloudError> {
    let data = &message["checksummedData"];
    let content = B64
        .decode(text(data, "content"))
        .map_err(|_| invalid("content is not base64"))?;
    if let Some(crc) = data["crc32c"].as_u64() {
        if u64::from(hash::crc32c(&content)) != crc {
            return Err(invalid("the data does not match its crc32c"));
        }
    }
    Ok(content)
}

/// Checks the whole object's checksums, as the client declared them.
fn verify(checksums: &Value, data: &[u8]) -> Result<(), CloudError> {
    if checksums["crc32c"]
        .as_u64()
        .is_some_and(|c| c != u64::from(hash::crc32c(data)))
    {
        return Err(invalid("the object does not match its crc32c"));
    }
    if checksums["md5Hash"]
        .as_str()
        .is_some_and(|m| m != B64.encode(hash::md5(data)))
    {
        return Err(invalid("the object does not match its md5_hash"));
    }
    Ok(())
}

/// Upload data not yet persisted, counted against [`BUFFERED_LIMIT`].
#[derive(Default)]
struct Buffer(Vec<u8>);

impl Buffer {
    fn extend(&mut self, data: &[u8]) -> Result<(), CloudError> {
        let held = BUFFERED.fetch_add(data.len(), Ordering::Relaxed);
        if held.saturating_add(data.len()) > BUFFERED_LIMIT {
            BUFFERED.fetch_sub(data.len(), Ordering::Relaxed);
            return Err(CloudError::new(
                ErrorKind::Throttled,
                "MCLE: too much upload data is buffered; use a resumable upload",
            ));
        }
        self.0.extend_from_slice(data);
        Ok(())
    }

    fn take(&mut self) -> Vec<u8> {
        BUFFERED.fetch_sub(self.0.len(), Ordering::Relaxed);
        std::mem::take(&mut self.0)
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.take();
    }
}

/// An upload in progress on one stream. Dropped before it finishes, a resumable session keeps
/// what arrived and a single-shot one is discarded.
struct Upload<'a> {
    storage: &'a Storage,
    ctx: &'a RequestContext,
    bucket: String,
    /// The engine's session id.
    id: String,
    resumable: bool,
    persisted: u64,
    buffer: Buffer,
    /// Whole-object checksums and size the client declared.
    checksums: Value,
    size: Option<i64>,
    done: bool,
}

impl Upload<'_> {
    fn received(&self) -> u64 {
        self.persisted + self.buffer.0.len() as u64
    }

    fn flush(&mut self) -> Result<(), CloudError> {
        if self.buffer.0.is_empty() {
            return Ok(());
        }
        let data = self.buffer.take();
        let len = data.len() as u64;
        let b = self.storage.object_bucket(self.ctx, &self.bucket)?;
        self.storage
            .objects
            .append(self.ctx, &b, &self.id, self.persisted, data)?;
        self.persisted += len;
        Ok(())
    }

    /// Takes the data of a message that starts at `write_offset`, skipping what is already held.
    fn accept(&mut self, message: &Value) -> Result<(), CloudError> {
        let offset = u64::try_from(number(&message["writeOffset"])?)
            .map_err(|_| out_of_range("write_offset must not be negative"))?;
        let Some(skip) = self.received().checked_sub(offset) else {
            return Err(out_of_range(format!(
                "write_offset {offset} is beyond the {} bytes received",
                self.received()
            )));
        };
        if let Some(c) = message.get("objectChecksums") {
            self.checksums = c.clone();
        }
        let data = chunk(message)?;
        let skip = usize::try_from(skip).unwrap_or(usize::MAX);
        if let Some(rest) = data.get(skip..) {
            self.buffer.extend(rest)?;
        }
        if self.resumable && self.buffer.0.len() >= FLUSH {
            self.flush()?;
        }
        Ok(())
    }

    fn whole(&self) -> Result<Vec<u8>, CloudError> {
        let b = self.storage.object_bucket(self.ctx, &self.bucket)?;
        let up = self.storage.objects.upload(self.ctx, &b, &self.id)?;
        let mut all = Vec::new();
        for part in up.parts.values() {
            all.extend_from_slice(&part.data);
        }
        all.extend_from_slice(&self.buffer.0);
        Ok(all)
    }

    /// Makes the object: the JSON API's last `PUT` of a resumable upload.
    async fn finish(&mut self) -> Result<Value, CloudError> {
        let total = self.received();
        if self.size.is_some_and(|s| u64::try_from(s) != Ok(total)) {
            return Err(invalid(format!(
                "object_size does not match the {total} bytes received"
            )));
        }
        if self.checksums.as_object().is_some_and(|c| !c.is_empty()) {
            let checked = verify(&self.checksums, &self.whole()?);
            if let Err(e) = checked {
                // A failed upload has to start again.
                self.resumable = false;
                return Err(e);
            }
        }
        let data = self.buffer.take();
        let range = match data.is_empty() {
            true => format!("bytes */{total}"),
            false => format!("bytes {}-{}/{total}", self.persisted, total - 1),
        };
        let mut put = Rest::new("PUT", session_path(&self.bucket))
            .query("uploadType", "resumable")
            .query("upload_id", &self.id);
        put.headers.push(("content-range".into(), range));
        put.raw = data.into();
        let out = self.storage.rest(self.ctx, put).await?;
        // Had it failed or been dropped, the session would be kept or discarded as usual.
        self.done = true;
        Ok(convert::object_to_proto(&json_of(out)))
    }
}

impl Drop for Upload<'_> {
    fn drop(&mut self) {
        if self.done {
        } else if self.resumable {
            // Nothing can be reported from here; the client asks what was persisted.
            let _ = self.flush();
        } else if let Ok(b) = self.storage.object_bucket(self.ctx, &self.bucket) {
            self.storage.objects.abort(self.ctx, &b, &self.id);
        }
    }
}

/// Upload ids carry the bucket, which a request that resumes one does not name.
fn session(upload_id: &str) -> Result<(&str, &str), CloudError> {
    upload_id
        .split_once('/')
        .filter(|(b, id)| !b.is_empty() && !id.is_empty())
        .ok_or_else(|| CloudError::new(ErrorKind::NotFound, "No such upload session"))
}

impl Storage {
    async fn rest(&self, ctx: &RequestContext, call: Rest) -> Result<OpOutput, CloudError> {
        let out = self
            .host
            .invoker()?
            .call(InternalCall {
                cloud: CloudId::GCP,
                target: CallTarget::Rest {
                    method: call.method.into(),
                    path: call.path,
                },
                sandbox: ctx.sandbox.clone(),
                principal: ctx.principal.clone(),
                scope: ctx.scope.clone(),
                query: call.query,
                headers: call.headers,
                body: call.body,
                raw: call.raw,
                origin: ResourceId::GcpName {
                    service: Some("storage.googleapis.com".into()),
                    path: ctx.op.clone(),
                },
                depth: 0,
            })
            .await?;
        match out.status {
            304 => Err(
                invalid("At least one of the pre-conditions you specified did not hold.")
                    .with_code("FAILED_PRECONDITION"),
            ),
            _ => Ok(out),
        }
    }

    async fn rest_json(&self, ctx: &RequestContext, call: Rest) -> Result<Value, CloudError> {
        self.rest(ctx, call).await.map(json_of)
    }

    pub(crate) async fn grpc(
        &self,
        ctx: &RequestContext,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let Some(first) = input.recv().await else {
            return Ok(());
        };
        let first = first?;
        let method = ctx.op.rsplit_once('/').map_or("", |(_, m)| m);
        let response = match method {
            "WriteObject" => self.write_stream(ctx, first, input, output, false).await?,
            "BidiWriteObject" => self.write_stream(ctx, first, input, output, true).await?,
            "ReadObject" => return self.read_object(ctx, &first, output).await,
            "BidiReadObject" => return self.bidi_read(ctx, first, input, output).await,
            "StartResumableWrite" => self.start_resumable_write(ctx, &first).await?,
            "QueryWriteStatus" => self.query_write_status(ctx, &first).await?,
            "CancelResumableWrite" => self.cancel_write(ctx, &first).await?,
            "GetObject" | "ListObjects" | "UpdateObject" | "DeleteObject" | "ComposeObject"
            | "RewriteObject" => self.object_call(ctx, method, &first).await?,
            _ => self.bucket_call(ctx, method, &first).await?,
        };
        match response {
            Value::Null => Ok(()),
            response => output.send(response).await,
        }
    }

    async fn bucket_call(
        &self,
        ctx: &RequestContext,
        method: &str,
        m: &Value,
    ) -> Result<Value, CloudError> {
        const METAGENERATION: [(&str, &str); 2] = [
            ("ifMetagenerationMatch", "ifMetagenerationMatch"),
            ("ifMetagenerationNotMatch", "ifMetagenerationNotMatch"),
        ];
        match method {
            "GetBucket" => {
                let bucket = bucket_name(text(m, "name"))?;
                let call =
                    Rest::new("GET", bucket_path(bucket)).with(conditions(m, &METAGENERATION)?);
                let b = self.rest_json(ctx, call).await?;
                Ok(convert::pruned(convert::bucket_to_proto(&b), m))
            }
            "ListBuckets" => {
                let project = convert::project(text(m, "parent"))?
                    .ok_or_else(|| invalid("parent must name a project"))?;
                let size = number(&m["pageSize"])?;
                if size < 0 {
                    return Err(invalid("page_size must not be negative"));
                }
                let mut call = Rest::new("GET", "/storage/v1/b")
                    .query("project", project)
                    .query("prefix", text(m, "prefix"))
                    .query("pageToken", text(m, "pageToken"));
                if size > 0 {
                    call = call.query("maxResults", size.to_string());
                }
                let page = self.rest_json(ctx, call).await?;
                let buckets: Vec<Value> = page["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|b| convert::pruned(convert::bucket_to_proto(b), m))
                    .collect();
                Ok(json!({"buckets": buckets, "nextPageToken": text(&page, "nextPageToken")}))
            }
            "CreateBucket" => {
                refuse(
                    m,
                    &[
                        "predefinedAcl",
                        "predefinedDefaultObjectAcl",
                        "enableObjectRetention",
                    ],
                )?;
                let parent = convert::project(text(m, "parent"))?;
                let named = match text(&m["bucket"], "project") {
                    "" => None,
                    p => convert::project(p)?,
                };
                let project = parent
                    .or(named)
                    .ok_or_else(|| invalid("bucket.project must name a project"))?;
                let mut body = convert::bucket_from_proto(&m["bucket"])?;
                body.insert("name".into(), json!(text(m, "bucketId")));
                let call = Rest::new("POST", "/storage/v1/b")
                    .query("project", project)
                    .body(Value::Object(body));
                let b = self.rest_json(ctx, call).await.map_err(|e| {
                    match e.kind == ErrorKind::Conflict {
                        true => e.with_code("ALREADY_EXISTS"),
                        false => e,
                    }
                })?;
                Ok(convert::bucket_to_proto(&b))
            }
            "UpdateBucket" => {
                refuse(m, &["predefinedAcl", "predefinedDefaultObjectAcl"])?;
                let bucket = bucket_name(text(&m["bucket"], "name"))?;
                let labels = self
                    .bucket(ctx, bucket)
                    .map(|r| r.body["labels"].clone())
                    .unwrap_or_default();
                let call = Rest::new("PATCH", bucket_path(bucket))
                    .with(conditions(m, &METAGENERATION)?)
                    .body(convert::bucket_patch(m, &labels)?);
                let b = self.rest_json(ctx, call).await?;
                Ok(convert::bucket_to_proto(&b))
            }
            "DeleteBucket" => {
                let bucket = bucket_name(text(m, "name"))?;
                let call =
                    Rest::new("DELETE", bucket_path(bucket)).with(conditions(m, &METAGENERATION)?);
                self.rest(ctx, call)
                    .await
                    .map_err(|e| match e.kind == ErrorKind::Conflict {
                        true => e.with_code("FAILED_PRECONDITION"),
                        false => e,
                    })?;
                Ok(json!({}))
            }
            "GetIamPolicy" | "SetIamPolicy" | "TestIamPermissions" => {
                let resource = text(m, "resource");
                if resource.contains("/objects/") || resource.contains("/managedFolders/") {
                    return Err(unsupported("IAM policies below a bucket"));
                }
                let path = format!("{}/iam", bucket_path(bucket_name(resource)?));
                let call = match method {
                    "GetIamPolicy" => {
                        let version = number(&m["options"]["requestedPolicyVersion"])?;
                        Rest::new("GET", path)
                            .query("optionsRequestedPolicyVersion", version.to_string())
                    }
                    "SetIamPolicy" => {
                        refuse(m, &["updateMask"])?;
                        Rest::new("PUT", path).body(m["policy"].clone())
                    }
                    _ => m["permissions"].as_array().into_iter().flatten().fold(
                        Rest::new("GET", format!("{path}/testPermissions")),
                        |call, p| call.query("permissions", p.as_str().unwrap_or_default()),
                    ),
                };
                self.rest_json(ctx, call).await
            }
            _ => Err(unsupported(method)),
        }
    }

    async fn object_call(
        &self,
        ctx: &RequestContext,
        method: &str,
        m: &Value,
    ) -> Result<Value, CloudError> {
        match method {
            "GetObject" => {
                refuse(
                    m,
                    &["softDeleted", "restoreToken", "commonObjectRequestParams"],
                )?;
                let bucket = bucket_name(text(m, "bucket"))?;
                let call = Rest::new("GET", object_path(bucket, text(m, "object"))?)
                    .query("generation", generation(m)?)
                    .with(conditions(m, &PRECONDITIONS)?);
                let o = self.rest_json(ctx, call).await?;
                Ok(convert::pruned(convert::object_to_proto(&o), m))
            }
            "ListObjects" => {
                refuse(
                    m,
                    &[
                        "softDeleted",
                        "includeFoldersAsPrefixes",
                        "matchGlob",
                        "filter",
                    ],
                )?;
                let bucket = bucket_name(text(m, "parent"))?;
                let size = number(&m["pageSize"])?;
                if size < 0 {
                    return Err(invalid("page_size must not be negative"));
                }
                let flag = |f: &str| match m[f].as_bool() {
                    Some(true) => "true",
                    _ => "",
                };
                let mut call = Rest::new("GET", format!("{}/o", bucket_path(bucket)))
                    .query("prefix", text(m, "prefix"))
                    .query("delimiter", text(m, "delimiter"))
                    .query("pageToken", text(m, "pageToken"))
                    .query("startOffset", text(m, "lexicographicStart"))
                    .query("endOffset", text(m, "lexicographicEnd"))
                    .query("versions", flag("versions"))
                    .query("includeTrailingDelimiter", flag("includeTrailingDelimiter"));
                if size > 0 {
                    call = call.query("maxResults", size.to_string());
                }
                let page = self.rest_json(ctx, call).await?;
                let objects: Vec<Value> = page["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|o| convert::pruned(convert::object_to_proto(o), m))
                    .collect();
                Ok(json!({
                    "objects": objects,
                    "prefixes": page["prefixes"].as_array().cloned().unwrap_or_default(),
                    "nextPageToken": text(&page, "nextPageToken"),
                }))
            }
            "UpdateObject" => {
                refuse(
                    m,
                    &[
                        "predefinedAcl",
                        "commonObjectRequestParams",
                        "overrideUnlockedRetention",
                    ],
                )?;
                let o = &m["object"];
                let bucket = bucket_name(text(o, "bucket"))?;
                let generation = generation(o)?;
                let gen = Some(generation.as_str()).filter(|g| !g.is_empty());
                let metadata = self
                    .object_bucket(ctx, bucket)
                    .and_then(|b| self.objects.resource(ctx, &b, text(o, "name"), gen))
                    .map(|(_, view)| view["metadata"].clone())
                    .unwrap_or_default();
                let call = Rest::new("PATCH", object_path(bucket, text(o, "name"))?)
                    .body(convert::object_patch(m, &metadata)?)
                    .query("generation", generation)
                    .with(conditions(m, &PRECONDITIONS)?);
                let o = self.rest_json(ctx, call).await?;
                Ok(convert::object_to_proto(&o))
            }
            "DeleteObject" => {
                refuse(m, &["commonObjectRequestParams"])?;
                let bucket = bucket_name(text(m, "bucket"))?;
                let call = Rest::new("DELETE", object_path(bucket, text(m, "object"))?)
                    .query("generation", generation(m)?)
                    .with(conditions(m, &PRECONDITIONS)?);
                self.rest(ctx, call).await?;
                Ok(json!({}))
            }
            "ComposeObject" => {
                refuse(
                    m,
                    &[
                        "destinationPredefinedAcl",
                        "kmsKey",
                        "commonObjectRequestParams",
                        "objectChecksums",
                        "deleteSourceObjects",
                    ],
                )?;
                let d = &m["destination"];
                let bucket = bucket_name(text(d, "bucket"))?;
                let path = format!("{}/compose", object_path(bucket, text(d, "name"))?);
                let call = Rest::new("POST", path)
                    .with(conditions(
                        m,
                        &[
                            ("ifGenerationMatch", "ifGenerationMatch"),
                            ("ifMetagenerationMatch", "ifMetagenerationMatch"),
                        ],
                    )?)
                    .body(json!({
                        "sourceObjects": m["sourceObjects"].as_array().cloned().unwrap_or_default(),
                        "destination": convert::object_from_proto(d)?,
                    }));
                let o = self.rest_json(ctx, call).await?;
                Ok(convert::object_to_proto(&o))
            }
            "RewriteObject" => {
                refuse(
                    m,
                    &[
                        "destinationKmsKey",
                        "rewriteToken",
                        "destinationPredefinedAcl",
                        "copySourceEncryptionAlgorithm",
                        "copySourceEncryptionKeyBytes",
                        "copySourceEncryptionKeySha256Bytes",
                        "commonObjectRequestParams",
                        "objectChecksums",
                    ],
                )?;
                let source = bucket_name(text(m, "sourceBucket"))?;
                let destination = bucket_name(text(m, "destinationBucket"))?;
                let path = format!(
                    "{}/rewriteTo/b/{}/o/{}",
                    object_path(source, text(m, "sourceObject"))?,
                    urlencode(destination),
                    urlencode(text(m, "destinationName")),
                );
                if text(m, "destinationName").is_empty() {
                    return Err(invalid("destination_name is required"));
                }
                let mut query = conditions(m, &PRECONDITIONS)?;
                query.extend(conditions(
                    m,
                    &[
                        ("ifSourceGenerationMatch", "ifSourceGenerationMatch"),
                        ("ifSourceGenerationNotMatch", "ifSourceGenerationNotMatch"),
                        ("ifSourceMetagenerationMatch", "ifSourceMetagenerationMatch"),
                        (
                            "ifSourceMetagenerationNotMatch",
                            "ifSourceMetagenerationNotMatch",
                        ),
                    ],
                )?);
                let source_generation = number(&m["sourceGeneration"])?;
                if source_generation != 0 {
                    query.push(("sourceGeneration".into(), source_generation.to_string()));
                }
                let call = Rest::new("POST", path).with(query).body(Value::Object(
                    convert::object_from_proto(&m["destination"])?,
                ));
                let out = self.rest_json(ctx, call).await?;
                Ok(json!({
                    "totalBytesRewritten": out["totalBytesRewritten"],
                    "objectSize": out["objectSize"],
                    "done": out["done"],
                    "resource": convert::object_to_proto(&out["resource"]),
                }))
            }
            _ => Err(unsupported(method)),
        }
    }

    /// Opens a resumable session for a `WriteObjectSpec`: the bucket and the engine's id.
    async fn start_session(
        &self,
        ctx: &RequestContext,
        spec: &Value,
        checksums: &Value,
    ) -> Result<(String, String), CloudError> {
        refuse(spec, &["predefinedAcl", "appendable"])?;
        let resource = &spec["resource"];
        let bucket = bucket_name(text(resource, "bucket"))?.to_string();
        let mut body = convert::object_from_proto(resource)?;
        body.insert("name".into(), json!(text(resource, "name")));
        if !checksums.is_null() {
            body.insert("grpcChecksums".into(), checksums.clone());
        }
        if !spec["objectSize"].is_null() {
            body.insert("grpcSize".into(), json!(number(&spec["objectSize"])?));
        }
        let body = Value::Object(body);
        let mut call = Rest::new("POST", session_path(&bucket))
            .query("uploadType", "resumable")
            .with(conditions(spec, &PRECONDITIONS)?);
        call.raw = body.to_string().into();
        call.body = body;
        let out = self.rest(ctx, call).await?;
        let id = header(&out, "location")
            .and_then(|l| l.rsplit_once("upload_id="))
            .map(|(_, id)| id.to_string())
            .ok_or_else(|| CloudError::internal("MCLE: no upload session was opened"))?;
        Ok((bucket, id))
    }

    async fn start_resumable_write(
        &self,
        ctx: &RequestContext,
        m: &Value,
    ) -> Result<Value, CloudError> {
        refuse(m, &["commonObjectRequestParams"])?;
        let checksums = m.get("objectChecksums").unwrap_or(&Value::Null);
        let (bucket, id) = self
            .start_session(ctx, &m["writeObjectSpec"], checksums)
            .await?;
        Ok(json!({"uploadId": format!("{bucket}/{id}")}))
    }

    /// The JSON API's status query, which also authorizes the caller for the session: the bytes
    /// persisted.
    async fn status(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        id: &str,
    ) -> Result<u64, CloudError> {
        let mut call = Rest::new("PUT", session_path(bucket))
            .query("uploadType", "resumable")
            .query("upload_id", id);
        call.headers
            .push(("content-range".into(), "bytes */*".into()));
        self.rest(ctx, call).await?;
        let b = self.object_bucket(ctx, bucket)?;
        Ok(received(&self.objects.upload(ctx, &b, id)?))
    }

    async fn query_write_status(
        &self,
        ctx: &RequestContext,
        m: &Value,
    ) -> Result<Value, CloudError> {
        refuse(m, &["commonObjectRequestParams"])?;
        let (bucket, id) = session(text(m, "uploadId"))?;
        let persisted = self.status(ctx, bucket, id).await?;
        Ok(json!({"persistedSize": persisted.to_string()}))
    }

    async fn cancel_write(&self, ctx: &RequestContext, m: &Value) -> Result<Value, CloudError> {
        let (bucket, id) = session(text(m, "uploadId"))?;
        self.status(ctx, bucket, id).await?;
        let b = self.object_bucket(ctx, bucket)?;
        self.objects.abort(ctx, &b, id);
        Ok(json!({}))
    }

    /// The upload the first message of a write stream starts or resumes.
    async fn open_upload<'a>(
        &'a self,
        ctx: &'a RequestContext,
        first: &Value,
    ) -> Result<Upload<'a>, CloudError> {
        refuse(first, &["commonObjectRequestParams", "appendObjectSpec"])?;
        let resumed = text(first, "uploadId");
        let (bucket, id, persisted) = if resumed.is_empty() {
            let spec = &first["writeObjectSpec"];
            if spec.is_null() {
                return Err(invalid(
                    "the first message needs upload_id or write_object_spec",
                ));
            }
            let (bucket, id) = self.start_session(ctx, spec, &Value::Null).await?;
            (bucket, id, 0)
        } else {
            let (bucket, id) = session(resumed)?;
            let persisted = self.status(ctx, bucket, id).await?;
            (bucket.to_string(), id.to_string(), persisted)
        };
        let b = self.object_bucket(ctx, &bucket)?;
        let fields = self.objects.upload(ctx, &b, &id)?.meta["fields"].clone();
        Ok(Upload {
            storage: self,
            ctx,
            bucket,
            id,
            resumable: !resumed.is_empty(),
            persisted,
            buffer: Buffer::default(),
            checksums: fields["grpcChecksums"].clone(),
            size: fields["grpcSize"].as_i64(),
            done: false,
        })
    }

    /// `WriteObject`, or with `bidi` `BidiWriteObject`. Returns the last response to send.
    async fn write_stream(
        &self,
        ctx: &RequestContext,
        first: Value,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
        bidi: bool,
    ) -> Result<Value, CloudError> {
        let mut upload = self.open_upload(ctx, &first).await?;
        let mut message = first;
        loop {
            upload.accept(&message)?;
            if message["finishWrite"] == json!(true) {
                let resource = upload.finish().await?;
                // Nothing may follow; a `BidiWriteObject` client waits for the answer first.
                if !bidi && matches!(input.recv().await, Some(Ok(_))) {
                    return Err(invalid("a message follows finish_write"));
                }
                return Ok(json!({ "resource": resource }));
            }
            if message["flush"] == json!(true) && upload.resumable {
                upload.flush()?;
            }
            if message["stateLookup"] == json!(true) {
                output
                    .send(json!({"persistedSize": upload.received().to_string()}))
                    .await?;
            }
            match input.recv().await {
                Some(next) => message = next?,
                None => break,
            }
            let other = text(&message, "uploadId");
            if !message["writeObjectSpec"].is_null()
                || (!other.is_empty() && session(other)? != (&*upload.bucket, &*upload.id))
            {
                return Err(invalid("a stream cannot move to another upload"));
            }
        }
        if !upload.resumable {
            return Err(invalid(
                "the stream ended without finish_write; nothing was written",
            ));
        }
        upload.flush()?;
        upload.done = true;
        Ok(json!({"persistedSize": upload.persisted.to_string()}))
    }

    async fn read_object(
        &self,
        ctx: &RequestContext,
        m: &Value,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        refuse(m, &["commonObjectRequestParams"])?;
        let bucket = bucket_name(text(m, "bucket"))?;
        let name = text(m, "object");
        let offset = number(&m["readOffset"])?;
        let limit = number(&m["readLimit"])?;
        range(0, 0, limit)?;
        let call = Rest::new("GET", object_path(bucket, name)?)
            .query("alt", "media")
            .query("generation", generation(m)?)
            .with(conditions(m, &PRECONDITIONS)?);
        let got = self.rest(ctx, call).await?;
        // The call above authorized the read; the range is cut from what it returned.
        let served = header(&got, "x-goog-generation").map(str::to_string);
        let data = match got.body {
            Body::Bytes { data, .. } => data,
            _ => Bytes::new(),
        };
        let (start, end) = range(data.len(), offset, limit)?;
        let b = self.object_bucket(ctx, bucket)?;
        let (_, view) = self.objects.resource(ctx, &b, name, served.as_deref())?;
        let object = convert::object_to_proto(&view);
        let mut chunks: Vec<&[u8]> = data[start..end].chunks(CHUNK).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        for (i, piece) in chunks.into_iter().enumerate() {
            let mut response = json!({ "checksummedData": checksummed(piece) });
            if i == 0 {
                response["objectChecksums"] = object["checksums"].clone();
                response["metadata"] = convert::pruned(object.clone(), m);
                if offset != 0 || limit != 0 {
                    response["contentRange"] = json!({
                        "start": start.to_string(),
                        "end": end.to_string(),
                        "completeLength": data.len().to_string(),
                    });
                }
            }
            output.send(response).await?;
        }
        Ok(())
    }

    async fn bidi_read(
        &self,
        ctx: &RequestContext,
        first: Value,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let spec = &first["readObjectSpec"];
        refuse(
            spec,
            &["commonObjectRequestParams", "routingToken", "readMask"],
        )?;
        let bucket = bucket_name(text(spec, "bucket"))?;
        let name = text(spec, "object");
        let call = Rest::new("GET", object_path(bucket, name)?)
            .query("generation", generation(spec)?)
            .with(conditions(spec, &PRECONDITIONS)?);
        let found = self.rest_json(ctx, call).await?;
        let b = self.object_bucket(ctx, bucket)?;
        let (version, view) = self
            .objects
            .resource(ctx, &b, name, found["generation"].as_str())?;
        let mut head = json!({
            "metadata": convert::object_to_proto(&view),
            "readHandle": {"handle": B64.encode(&version.id)},
        });
        let mut message = first.clone();
        loop {
            let ranges = message["readRanges"].as_array();
            let ranges = ranges.map_or(&[][..], Vec::as_slice);
            if ranges.len() > MAX_RANGES {
                return Err(invalid(format!("at most {MAX_RANGES} ranges a request")));
            }
            if !head.is_null() {
                output.send(std::mem::take(&mut head)).await?;
            }
            for r in ranges {
                let (start, end) = range(
                    version.data.len(),
                    number(&r["readOffset"])?,
                    number(&r["readLength"])?,
                )?;
                let id = number(&r["readId"])?.to_string();
                let mut at = start;
                loop {
                    let to = end.min(at.saturating_add(CHUNK));
                    let piece = &version.data[at..to];
                    output
                        .send(json!({"objectDataRanges": [{
                            "checksummedData": checksummed(piece),
                            "readRange": {
                                "readOffset": at.to_string(),
                                "readLength": piece.len().to_string(),
                                "readId": id,
                            },
                            "rangeEnd": to == end,
                        }]}))
                        .await?;
                    if to == end {
                        break;
                    }
                    at = to;
                }
            }
            match input.recv().await {
                Some(next) => message = next?,
                None => return Ok(()),
            }
            if !message["readObjectSpec"].is_null() {
                return Err(invalid("a stream cannot move to another object"));
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ranges_count_from_either_end_and_never_overflow() {
        assert_eq!(range(10, 3, 4).unwrap(), (3, 7));
        assert_eq!(range(10, -4, 2).unwrap(), (6, 8));
        assert_eq!(range(10, i64::MIN, i64::MAX).unwrap(), (0, 10));
        assert_eq!(range(10, 10, 0).unwrap(), (10, 10));
        for (offset, length) in [(11, 0), (i64::MAX, 0), (0, -1)] {
            assert_eq!(range(10, offset, length).unwrap_err().code, "OUT_OF_RANGE");
        }
    }
}
