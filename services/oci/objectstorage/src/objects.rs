//! Objects on the shared object engine: versions, conditional requests, ranges, delimiter
//! listings, multipart uploads and renames.

use crate::events;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_cloud_oci::hash::md5;
use mcle_engine_crud::CrudEngine;
use mcle_engine_object::{
    parse_range, Conditions, Entry, ListQuery, NewObject, ObjectEngine, ObjectError, Part,
    Precondition, Version, Versioning,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{Body, CloudError, Host, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use time::OffsetDateTime;

/// Objects as stored before the object engine, in the CRUD store.
const LEGACY: &str = "oci.object";
const MAX_LIMIT: usize = 1000;
pub const TIERS: [&str; 3] = ["Standard", "InfrequentAccess", "Archive"];

/// A bucket as the object operations see it.
pub struct Bucket {
    pub namespace: String,
    pub name: String,
    pub versioning: Versioning,
    pub id: String,
    pub compartment: String,
    /// `objectEventsEnabled`.
    pub events: bool,
    /// Tier new objects get when the request names none.
    pub tier: String,
}

impl Bucket {
    pub(crate) fn key(&self) -> String {
        format!("oci/{}/{}", self.namespace, self.name)
    }

    /// From the bucket's `versioning` field: `Enabled`, `Suspended` or `Disabled`.
    pub fn versioning(field: Option<&str>) -> Versioning {
        match field {
            Some("Enabled") => Versioning::Enabled,
            Some("Suspended") => Versioning::Suspended,
            _ => Versioning::Unversioned,
        }
    }
}

pub struct Objects {
    pub(crate) engine: ObjectEngine,
    pub(crate) legacy: CrudEngine,
    pub(crate) host: Host,
}

fn error(kind: ErrorKind, status: u16, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn not_found(bucket: &str, name: &str) -> CloudError {
    error(
        ErrorKind::NotFound,
        404,
        "ObjectNotFound",
        format!("The object '{name}' was not found in the bucket '{bucket}'"),
    )
}

fn no_upload(id: &str) -> CloudError {
    error(
        ErrorKind::NotFound,
        404,
        "NoSuchUpload",
        format!("The upload '{id}' does not exist"),
    )
}

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, 400, "InvalidParameter", msg)
}

/// RFC 7231 date, as `last-modified` carries it.
fn http_date(t: OffsetDateTime) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[t.weekday().number_days_from_monday() as usize],
        t.day(),
        MONTHS[t.month() as usize - 1],
        t.year(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

fn parse_http_date(s: &str) -> Option<OffsetDateTime> {
    use time::format_description::well_known::Rfc2822;
    OffsetDateTime::parse(&s.trim().replace("GMT", "+0000"), &Rfc2822).ok()
}

/// OCI compares ETags without quotes.
fn conditions(input: &OpInput) -> Conditions {
    let h = |n: &str| input.header(n).map(|v| v.trim_matches('"').to_string());
    Conditions {
        if_match: h("if-match"),
        if_none_match: h("if-none-match"),
        ..Default::default()
    }
}

fn precondition(input: &OpInput, p: Precondition) -> CloudError {
    let code = if input.header("if-match").is_some() {
        "IfMatchFailed"
    } else {
        "IfNoneMatchFailed"
    };
    match p {
        Precondition::NotModified => error(ErrorKind::InvalidArgument, 304, "NotModified", ""),
        Precondition::Failed => error(
            ErrorKind::InvalidArgument,
            412,
            code,
            "The precondition given in the request header failed",
        ),
    }
}

fn md5_b64(data: &[u8]) -> String {
    B64.encode(md5(data))
}

/// `<base64 MD5 of the parts' binary MD5s>-<count>`, OCI's `opc-multipart-md5`.
fn multipart_md5(parts: &[&Part]) -> String {
    let joined: Vec<u8> = parts.iter().flat_map(|p| md5(&p.data)).collect();
    format!("{}-{}", md5_b64(&joined), parts.len())
}

/// Version meta: content headers, `opc-meta-*` metadata and the MD5.
fn meta_from(fields: impl Fn(&str) -> Option<String>, metadata: Map<String, Value>) -> Value {
    json!({
        "contentType": fields("content-type").unwrap_or_else(|| "application/octet-stream".into()),
        "contentEncoding": fields("content-encoding"),
        "contentLanguage": fields("content-language"),
        "contentDisposition": fields("content-disposition"),
        "cacheControl": fields("cache-control"),
        "storageTier": fields("storage-tier").unwrap_or_else(|| "Standard".into()),
        "metadata": metadata,
    })
}

fn header_meta(input: &OpInput) -> Value {
    let mut metadata = Map::new();
    for (k, v) in &input.headers {
        if let Some(m) = k.to_ascii_lowercase().strip_prefix("opc-meta-") {
            metadata.insert(m.to_string(), json!(v));
        }
    }
    meta_from(|h| input.header(h).map(str::to_string), metadata)
}

fn body_meta(body: &Value) -> Value {
    let metadata = body["metadata"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            (
                k.strip_prefix("opc-meta-").unwrap_or(k).to_string(),
                v.clone(),
            )
        })
        .collect();
    let field = |h: &str| {
        let camel = match h {
            "content-type" => "contentType",
            "content-encoding" => "contentEncoding",
            "content-language" => "contentLanguage",
            "content-disposition" => "contentDisposition",
            "cache-control" => "cacheControl",
            _ => "storageTier",
        };
        body[camel].as_str().map(str::to_string)
    };
    meta_from(field, metadata)
}

fn summary(name: &str, v: &Version) -> Value {
    json!({
        "name": name,
        "size": v.size(),
        "md5": v.meta["md5"],
        "etag": v.etag,
        "timeCreated": v.meta["timeCreated"],
        "timeModified": mcle_cloud_oci::ts(v.modified),
        "storageTier": v.meta["storageTier"].as_str().unwrap_or("Standard"),
    })
}

impl Objects {
    pub fn new(host: &Host) -> Self {
        Self {
            engine: ObjectEngine::new(host),
            legacy: CrudEngine::new(host),
            host: host.clone(),
        }
    }

    /// Objects kept in the CRUD store by earlier releases move into the object engine.
    fn adopt_legacy(&self, ctx: &RequestContext, b: &Bucket) {
        for r in self.legacy.list(&ctx.sandbox, LEGACY, &b.name) {
            if r.parent != b.name {
                continue;
            }
            let o = &r.body;
            let mut meta = o.clone();
            if let Some(m) = meta.as_object_mut() {
                for f in ["name", "size", "etag", "lastModified", "data"] {
                    m.remove(f);
                }
            }
            let entry = Entry {
                versions: vec![Version {
                    id: mcle_engine_object::NULL_VERSION.into(),
                    delete_marker: false,
                    etag: o["etag"].as_str().unwrap_or_default().to_string(),
                    data: B64
                        .decode(o["data"].as_str().unwrap_or_default())
                        .unwrap_or_default(),
                    modified: o["lastModified"]
                        .as_str()
                        .and_then(parse_http_date)
                        .unwrap_or_else(|| self.host.clock.now()),
                    parts: Vec::new(),
                    meta,
                }],
            };
            let name = o["name"].as_str().unwrap_or_default();
            if self
                .engine
                .adopt(&ctx.sandbox, &b.key(), name, &entry)
                .is_ok()
            {
                self.legacy.delete(&ctx.sandbox, LEGACY, &r.id);
            }
        }
    }

    fn tiered(&self, mut summary: Value, v: &Version) -> Value {
        if let Some(state) = self.archival_state(v) {
            summary["archivalState"] = json!(state);
        }
        summary
    }

    pub fn is_empty(&self, ctx: &RequestContext, b: &Bucket) -> bool {
        self.adopt_legacy(ctx, b);
        self.engine.is_empty(&ctx.sandbox, &b.key())
            && self.engine.uploads(&ctx.sandbox, &b.key()).is_empty()
    }

    /// Number and total size of the objects currently in the bucket.
    pub fn usage(&self, ctx: &RequestContext, b: &Bucket) -> (usize, u64) {
        self.adopt_legacy(ctx, b);
        let q = ListQuery {
            max: usize::MAX,
            ..Default::default()
        };
        let items = self.engine.list(&ctx.sandbox, &b.key(), &q).items;
        let bytes = items.iter().map(|i| i.version.size()).sum();
        (items.len(), bytes)
    }

    pub fn purge(&self, ctx: &RequestContext, b: &Bucket) {
        self.engine.purge(&ctx.sandbox, &b.key());
    }

    fn missing(&self, b: &Bucket, name: &str, e: ObjectError) -> CloudError {
        match e {
            ObjectError::NoSuchKey | ObjectError::NoSuchVersion | ObjectError::DeleteMarker(_) => {
                not_found(&b.name, name)
            }
            ObjectError::NoSuchUpload => no_upload(""),
            ObjectError::InvalidPart(n) => invalid(format!(
                "Part {n} was not uploaded or its ETag does not match"
            )),
            ObjectError::InvalidPartOrder | ObjectError::EntityTooSmall(_) => {
                invalid("The parts to commit are not valid")
            }
            ObjectError::Precondition(_) => error(
                ErrorKind::InvalidArgument,
                412,
                "IfMatchFailed",
                "The precondition given in the request header failed",
            ),
            ObjectError::Store(m) => CloudError::internal(m),
        }
    }

    fn version_headers(&self, mut out: OpOutput, v: &Version, b: &Bucket) -> OpOutput {
        out = out
            .with_header("etag", v.etag.clone())
            .with_header("last-modified", http_date(v.modified));
        if b.versioning != Versioning::Unversioned {
            out = out.with_header("version-id", v.id.clone());
        }
        out
    }

    /// The tier a new object gets, or an error for a name that is not a tier.
    fn tier(b: &Bucket, asked: Option<&str>) -> Result<String, CloudError> {
        let tier = asked.filter(|t| !t.is_empty()).unwrap_or(&b.tier);
        if !TIERS.contains(&tier) {
            return Err(invalid(format!("Unknown storage tier {tier}")));
        }
        if b.tier == "Archive" && tier != "Archive" {
            return Err(invalid(
                "Objects of an Archive bucket are in the Archive tier",
            ));
        }
        Ok(tier.to_string())
    }

    /// `Archived` or `Restored` for a version in the Archive tier, otherwise nothing.
    pub fn archival_state(&self, v: &Version) -> Option<&'static str> {
        if v.meta["storageTier"] != "Archive" {
            return None;
        }
        let now = mcle_cloud_oci::ts(self.host.clock.now());
        let restored = v.meta["restoredUntil"]
            .as_str()
            .is_some_and(|until| until > now.as_str());
        Some(if restored { "Restored" } else { "Archived" })
    }

    /// An archived object cannot be read until it is restored.
    pub fn readable(&self, v: &Version) -> Result<(), CloudError> {
        if self.archival_state(v) == Some("Archived") {
            return Err(error(
                ErrorKind::Conflict,
                409,
                "NotRestored",
                "The object is archived. Restore it before reading it.",
            ));
        }
        Ok(())
    }

    fn write(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        input: &OpInput,
    ) -> Result<Version, CloudError> {
        let data = input.raw.to_vec();
        let mut meta = header_meta(input);
        meta["storageTier"] = json!(Self::tier(b, input.header("storage-tier"))?);
        meta["md5"] = json!(md5_b64(&data));
        meta["timeCreated"] = json!(mcle_cloud_oci::ts(self.host.clock.now()));
        let obj = NewObject {
            data,
            etag: self.host.ids.uuid().to_string(),
            meta,
            parts: Vec::new(),
            id: None,
        };
        self.engine
            .put(
                &ctx.sandbox,
                &b.key(),
                name,
                obj,
                b.versioning,
                &conditions(input),
            )
            .map_err(|e| match e {
                ObjectError::Precondition(p) => precondition(input, p),
                e => self.missing(b, name, e),
            })
    }

    /// Serves object operation `op` on bucket `b`.
    pub fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.adopt_legacy(ctx, b);
        self.sweep(ctx, b);
        let name = input.param("objectName").unwrap_or_default().to_string();
        let sb = &ctx.sandbox;
        let key = b.key();
        let version_id = input.query("versionId").filter(|v| !v.is_empty());
        match op {
            "PutObject" | "DeleteObject" | "CommitMultipartUpload" => {
                self.writable(ctx, b, &name)?
            }
            "RenameObject" => {
                for f in ["sourceName", "newName"] {
                    self.writable(ctx, b, input.body[f].as_str().unwrap_or_default())?;
                }
            }
            _ => {}
        }
        match op {
            "PutObject" => {
                let existed = self.engine.get(sb, &key, &name, None).is_ok();
                let v = self.write(ctx, b, &name, input)?;
                let event = if existed {
                    events::UPDATE
                } else {
                    events::CREATE
                };
                self.emit(ctx, b, event, &name, &v);
                Ok(self
                    .version_headers(OpOutput::empty(200), &v, b)
                    .with_header(
                        "opc-content-md5",
                        v.meta["md5"].as_str().unwrap_or_default(),
                    ))
            }
            "GetObject" | "HeadObject" => {
                self.read(ctx, b, &name, version_id, input, op == "HeadObject")
            }
            "DeleteObject" => {
                let cond = conditions(input);
                if !cond.is_empty() {
                    let current = self.engine.get(sb, &key, &name, version_id).ok();
                    cond.check(current.as_ref(), false)
                        .map_err(|p| precondition(input, p))?;
                }
                let before = self.engine.get(sb, &key, &name, version_id);
                if version_id.is_none() && before.is_err() {
                    return Err(not_found(&b.name, &name));
                }
                let d = self
                    .engine
                    .delete(sb, &key, &name, version_id, b.versioning)
                    .map_err(|e| self.missing(b, &name, e))?;
                if let Ok(v) = &before {
                    self.emit(ctx, b, events::DELETE, &name, v);
                }
                let mut out = OpOutput::empty(204)
                    .with_header("last-modified", http_date(self.host.clock.now()))
                    .with_header("is-delete-marker", d.delete_marker.to_string());
                if let Some(v) = d
                    .version
                    .filter(|_| b.versioning != Versioning::Unversioned)
                {
                    out = out.with_header("version-id", v);
                }
                Ok(out)
            }
            "ListObjects" => self.list(ctx, b, input),
            "ListObjectVersions" => self.list_versions(ctx, b, input),
            "RenameObject" => {
                let body = &input.body;
                let src = body["sourceName"].as_str().unwrap_or_default();
                let dst = body["newName"].as_str().unwrap_or_default();
                if src.is_empty() || dst.is_empty() {
                    return Err(invalid("sourceName and newName are required"));
                }
                let v = self
                    .engine
                    .get(sb, &key, src, None)
                    .map_err(|_| not_found(&b.name, src))?;
                let s = |f: &str| body[f].as_str().map(str::to_string);
                Conditions {
                    if_match: s("srcObjIfMatchETag"),
                    ..Default::default()
                }
                .check(Some(&v), false)
                .map_err(|_| {
                    error(
                        ErrorKind::InvalidArgument,
                        412,
                        "IfMatchFailed",
                        "The source object's ETag does not match",
                    )
                })?;
                let cond = Conditions {
                    if_match: s("newObjIfMatchETag"),
                    if_none_match: s("newObjIfNoneMatchETag"),
                    ..Default::default()
                };
                self.readable(&v)?;
                let source = v.clone();
                let obj = NewObject {
                    data: v.data,
                    etag: v.etag,
                    meta: v.meta,
                    parts: v.parts,
                    id: None,
                };
                let written = self
                    .engine
                    .put(sb, &key, dst, obj, b.versioning, &cond)
                    .map_err(|e| match e {
                        ObjectError::Precondition(_) => error(
                            ErrorKind::InvalidArgument,
                            412,
                            "IfMatchFailed",
                            "The precondition for the new object failed",
                        ),
                        e => self.missing(b, dst, e),
                    })?;
                self.engine
                    .delete(sb, &key, src, None, b.versioning)
                    .map_err(|e| self.missing(b, src, e))?;
                self.emit(ctx, b, events::DELETE, src, &source);
                self.emit(ctx, b, events::CREATE, dst, &written);
                Ok(OpOutput::empty(200))
            }
            "CreateMultipartUpload" => {
                let object = input.body["object"].as_str().unwrap_or_default();
                if object.is_empty() {
                    return Err(invalid("object is required"));
                }
                let mut meta = body_meta(&input.body);
                meta["storageTier"] = json!(Self::tier(b, input.body["storageTier"].as_str())?);
                let up = self
                    .engine
                    .create_upload(sb, &key, object, meta)
                    .map_err(|e| self.missing(b, object, e))?;
                Ok(OpOutput::json(self.upload_view(b, &up)))
            }
            "ListMultipartUploads" => {
                let ups: Vec<Value> = self
                    .engine
                    .uploads(sb, &key)
                    .iter()
                    .map(|u| self.upload_view(b, u))
                    .collect();
                Ok(OpOutput::json(json!(ups)))
            }
            "UploadPart"
            | "CommitMultipartUpload"
            | "AbortMultipartUpload"
            | "ListMultipartUploadParts" => {
                let id = input.query("uploadId").unwrap_or_default();
                let up = self
                    .engine
                    .upload(sb, &key, id)
                    .ok()
                    .filter(|u| u.key == name)
                    .ok_or_else(|| no_upload(id))?;
                match op {
                    "UploadPart" => {
                        let n: u32 = input
                            .query("uploadPartNum")
                            .and_then(|n| n.parse().ok())
                            .filter(|n| (1..=10000).contains(n))
                            .ok_or_else(|| invalid("uploadPartNum must be between 1 and 10000"))?;
                        let data = input.raw.to_vec();
                        let md5 = md5_b64(&data);
                        let part = self
                            .engine
                            .put_part(sb, &key, id, n, data, self.host.ids.uuid().to_string())
                            .map_err(|_| no_upload(id))?;
                        Ok(OpOutput::empty(200)
                            .with_header("etag", part.etag)
                            .with_header("opc-content-md5", md5))
                    }
                    "AbortMultipartUpload" => {
                        self.engine
                            .abort_upload(sb, &key, id)
                            .map_err(|_| no_upload(id))?;
                        Ok(OpOutput::empty(204))
                    }
                    "ListMultipartUploadParts" => {
                        let parts: Vec<Value> = up
                            .parts
                            .values()
                            .map(|p| json!({"partNumber": p.number, "etag": p.etag, "md5": md5_b64(&p.data), "size": p.data.len()}))
                            .collect();
                        Ok(OpOutput::json(json!(parts)))
                    }
                    _ => {
                        let existed = self.engine.get(sb, &key, &name, None).is_ok();
                        let out = self.commit(ctx, b, &name, id, input)?;
                        if let Ok(v) = self.engine.get(sb, &key, &name, None) {
                            let event = if existed {
                                events::UPDATE
                            } else {
                                events::CREATE
                            };
                            self.emit(ctx, b, event, &name, &v);
                        }
                        Ok(out)
                    }
                }
            }
            "UpdateObjectStorageTier" | "RestoreObjects" => self.change_tier(ctx, op, b, input),
            "BatchDeleteObjects" => self.batch_delete(ctx, b, input),
            _ => Err(CloudError::not_implemented(&ctx.service, op)),
        }
    }

    fn change_tier(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let body = &input.body;
        let name = body["objectName"].as_str().unwrap_or_default();
        let v = self
            .engine
            .get(&ctx.sandbox, &b.key(), name, body["versionId"].as_str())
            .map_err(|e| self.missing(b, name, e))?;
        let (tier, until) = if op == "RestoreObjects" {
            if v.meta["storageTier"] != "Archive" {
                return Err(invalid("Only an archived object can be restored"));
            }
            let hours = match &body["hours"] {
                Value::Null => 24,
                h => h
                    .as_i64()
                    .filter(|h| (1..=240).contains(h))
                    .ok_or_else(|| invalid("hours must be between 1 and 240"))?,
            };
            let until = self.host.clock.now() + time::Duration::hours(hours);
            ("Archive".to_string(), json!(mcle_cloud_oci::ts(until)))
        } else {
            let asked = body["storageTier"].as_str().filter(|t| !t.is_empty());
            let asked = asked.ok_or_else(|| invalid("storageTier is required"))?;
            if asked != "Archive" {
                self.readable(&v)?;
            }
            (Self::tier(b, Some(asked))?, Value::Null)
        };
        self.engine
            .update_meta(&ctx.sandbox, &b.key(), name, Some(&v.id), |m| {
                m["storageTier"] = json!(tier);
                m["restoredUntil"] = until;
            })
            .map_err(|e| self.missing(b, name, e))?;
        Ok(OpOutput::empty(200))
    }

    fn batch_delete(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let objects = input.body["objects"].as_array().filter(|o| !o.is_empty());
        let objects = objects.ok_or_else(|| invalid("objects must name at least one object"))?;
        if objects.len() > MAX_LIMIT {
            return Err(invalid("objects may name at most 1000 objects"));
        }
        let skip = input.body["isSkipDeletedResult"] == true;
        let (mut deleted, mut failed) = (Vec::new(), Vec::new());
        for o in objects {
            let name = o["objectName"].as_str().unwrap_or_default();
            let mut one = input.clone();
            one.path_params.push(("objectName".into(), name.into()));
            one.headers.retain(|(k, _)| !k.starts_with("if-"));
            if let Some(tag) = o["ifMatch"].as_str() {
                one.headers.push(("if-match".into(), tag.into()));
            }
            match self.serve(ctx, "DeleteObject", b, &one) {
                Ok(_) => deleted.push(json!({
                    "objectName": name,
                    "timeLastModified": mcle_cloud_oci::ts(self.host.clock.now()),
                })),
                Err(e) => failed.push(json!({
                    "objectName": name,
                    "statusCode": e.http_status,
                    "errorMessage": e.message,
                })),
            }
        }
        if skip {
            deleted.clear();
        }
        Ok(OpOutput::json(
            json!({"deleted": deleted, "failed": failed}),
        ))
    }

    fn upload_view(&self, b: &Bucket, u: &mcle_engine_object::Upload) -> Value {
        json!({
            "namespace": b.namespace,
            "bucket": b.name,
            "object": u.key,
            "uploadId": u.id,
            "timeCreated": mcle_cloud_oci::ts(u.initiated),
            "storageTier": u.meta["storageTier"].as_str().unwrap_or("Standard"),
        })
    }

    fn commit(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut chosen: Vec<(u32, String)> = input.body["partsToCommit"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                (
                    p["partNum"].as_u64().unwrap_or(0) as u32,
                    p["etag"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        if chosen.is_empty() {
            return Err(invalid("partsToCommit must name at least one part"));
        }
        chosen.sort_by_key(|p| p.0);
        let cond = conditions(input);
        if !cond.is_empty() {
            let current = self.engine.entry(&ctx.sandbox, &b.key(), name);
            cond.check(current.as_ref().and_then(Entry::latest), false)
                .map_err(|p| precondition(input, p))?;
        }
        let multipart = std::cell::RefCell::new(String::new());
        let v = self
            .engine
            .complete_upload(
                &ctx.sandbox,
                &b.key(),
                id,
                &chosen,
                0,
                |parts| {
                    *multipart.borrow_mut() = multipart_md5(parts);
                    self.host.ids.uuid().to_string()
                },
                b.versioning,
            )
            .map_err(|e| match e {
                ObjectError::NoSuchUpload => no_upload(id),
                e => self.missing(b, name, e),
            })?;
        let md5 = multipart.into_inner();
        self.engine
            .update_meta(&ctx.sandbox, &b.key(), name, Some(&v.id), |m| {
                m["multipartMd5"] = json!(md5);
                m["timeCreated"] = json!(mcle_cloud_oci::ts(v.modified));
            })
            .map_err(|e| self.missing(b, name, e))?;
        Ok(self
            .version_headers(OpOutput::empty(200), &v, b)
            .with_header("opc-multipart-md5", md5))
    }

    fn read(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        version_id: Option<&str>,
        input: &OpInput,
        head: bool,
    ) -> Result<OpOutput, CloudError> {
        let v = self
            .engine
            .get(&ctx.sandbox, &b.key(), name, version_id)
            .map_err(|e| self.missing(b, name, e))?;
        match conditions(input).check(Some(&v), true) {
            Ok(()) => {}
            Err(Precondition::NotModified) => {
                return Ok(self.version_headers(OpOutput::empty(304), &v, b));
            }
            Err(p) => return Err(precondition(input, p)),
        }
        if !head {
            self.readable(&v)?;
        }
        let size = v.size();
        let range = parse_range(input.header("range"), size).map_err(|_| {
            error(
                ErrorKind::InvalidArgument,
                416,
                "InvalidRange",
                "The requested range is not satisfiable",
            )
        })?;
        let m = &v.meta;
        let over = |q: &str, field: &str| {
            input
                .query(q)
                .map(str::to_string)
                .or_else(|| m[field].as_str().map(str::to_string))
        };
        let content_type = over("httpResponseContentType", "contentType")
            .unwrap_or_else(|| "application/octet-stream".into());
        let mut out = OpOutput::empty(if range.is_some() { 206 } else { 200 });
        out = self
            .version_headers(out, &v, b)
            .with_header("accept-ranges", "bytes")
            .with_header(
                "storage-tier",
                m["storageTier"].as_str().unwrap_or("Standard"),
            )
            .with_header("content-type", content_type.clone());
        if let Some(state) = self.archival_state(&v) {
            out = out.with_header("archival-state", state);
            if let Some(until) = m["restoredUntil"].as_str().filter(|_| state == "Restored") {
                out = out.with_header("time-of-archival", until);
            }
        }
        out = match m["multipartMd5"].as_str() {
            Some(mp) => out.with_header("opc-multipart-md5", mp),
            None => out.with_header("content-md5", m["md5"].as_str().unwrap_or_default()),
        };
        for (q, field, h) in [
            (
                "httpResponseContentEncoding",
                "contentEncoding",
                "content-encoding",
            ),
            (
                "httpResponseContentLanguage",
                "contentLanguage",
                "content-language",
            ),
            (
                "httpResponseContentDisposition",
                "contentDisposition",
                "content-disposition",
            ),
            ("httpResponseCacheControl", "cacheControl", "cache-control"),
        ] {
            if let Some(val) = over(q, field) {
                out = out.with_header(h, val);
            }
        }
        for (k, val) in m["metadata"].as_object().into_iter().flatten() {
            out = out.with_header(format!("opc-meta-{k}"), val.as_str().unwrap_or_default());
        }
        let data = match range {
            Some((s, e)) => {
                out = out.with_header("content-range", format!("bytes {s}-{e}/{size}"));
                v.data[s as usize..=e as usize].to_vec()
            }
            None => v.data,
        };
        if head {
            return Ok(out.with_header("content-length", data.len().to_string()));
        }
        out.body = Body::Bytes {
            content_type,
            data: data.into(),
        };
        Ok(out)
    }

    fn limit(input: &OpInput) -> Result<usize, CloudError> {
        match input.query("limit") {
            None => Ok(MAX_LIMIT),
            Some(l) => l
                .parse::<usize>()
                .ok()
                .filter(|l| (1..=MAX_LIMIT).contains(l))
                .ok_or_else(|| invalid("limit must be between 1 and 1000")),
        }
    }

    /// Names (objects and prefixes, in order) within `start`..`end`, after `startAfter`.
    fn window<'a>(input: &OpInput, names: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
        let start = input.query("start");
        let end = input.query("end");
        let after = input.query("startAfter");
        names
            .filter(|n| start.is_none_or(|s| *n >= s))
            .filter(|n| end.is_none_or(|e| *n < e))
            .filter(|n| after.is_none_or(|a| *n > a))
            .collect()
    }

    fn list(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let limit = Self::limit(input)?;
        let q = ListQuery {
            prefix: input.query("prefix").unwrap_or_default(),
            delimiter: input.query("delimiter"),
            max: usize::MAX,
            ..Default::default()
        };
        let l = self.engine.list(&ctx.sandbox, &b.key(), &q);
        let mut names: Vec<&str> = l
            .items
            .iter()
            .map(|i| i.key.as_str())
            .chain(l.prefixes.iter().map(String::as_str))
            .collect();
        names.sort_unstable();
        let window = Self::window(input, names.into_iter());
        let page = &window[..window.len().min(limit)];
        let objects: Vec<Value> = l
            .items
            .iter()
            .filter(|i| page.contains(&i.key.as_str()))
            .map(|i| self.tiered(summary(&i.key, &i.version), &i.version))
            .collect();
        let prefixes: Vec<&String> = l
            .prefixes
            .iter()
            .filter(|p| page.contains(&p.as_str()))
            .collect();
        let mut body = json!({"objects": objects, "prefixes": prefixes});
        if let Some(next) = window.get(page.len()) {
            body["nextStartWith"] = json!(next);
        }
        Ok(OpOutput::json(body))
    }

    fn list_versions(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let limit = Self::limit(input)?;
        let q = ListQuery {
            prefix: input.query("prefix").unwrap_or_default(),
            delimiter: input.query("delimiter"),
            max: usize::MAX,
            ..Default::default()
        };
        let l = self.engine.list_versions(&ctx.sandbox, &b.key(), &q);
        let keys = Self::window(input, l.items.iter().map(|i| i.key.as_str()));
        let rows: Vec<Value> = l
            .items
            .iter()
            .filter(|i| keys.contains(&i.key.as_str()))
            .map(|i| {
                let mut s = summary(&i.key, &i.version);
                s["versionId"] = json!(i.version.id);
                s["isDeleteMarker"] = json!(i.version.delete_marker);
                if i.version.delete_marker {
                    s["size"] = json!(0);
                }
                self.tiered(s, &i.version)
            })
            .collect();
        let offset: usize = input
            .query("page")
            .and_then(|p| p.parse().ok())
            .unwrap_or(0);
        let page: Vec<Value> = rows.iter().skip(offset).take(limit).cloned().collect();
        let mut out = OpOutput::json(json!({"items": page, "prefixes": l.prefixes}));
        if offset + page.len() < rows.len() {
            out = out.with_header("opc-next-page", (offset + page.len()).to_string());
        }
        Ok(out)
    }
}
