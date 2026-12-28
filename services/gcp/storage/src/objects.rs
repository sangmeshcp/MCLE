//! Cloud Storage objects on the shared object engine. Version ids are generations, and the
//! engine's ETag is the generation, so `ifGenerationMatch` is an atomic conditional write.

use crate::acl;
use crate::guard;
use base64::Engine as _;
use mcle_cloud_gcp::{hash, ts, uploads, xml};
use mcle_engine_crud::CrudEngine;
use mcle_engine_object::{
    parse_range, Conditions, Entry, ListQuery, NewObject, ObjectEngine, ObjectError, Upload,
    Version, Versioning,
};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{Body, CloudError, Host, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use time::OffsetDateTime;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const LEGACY: &str = "object";
/// Object metadata fields a client sets and Cloud Storage keeps as given.
pub const OBJECT_FIELDS: [&str; 11] = [
    "retention",
    "contentType",
    "contentEncoding",
    "contentLanguage",
    "contentDisposition",
    "cacheControl",
    "metadata",
    "storageClass",
    "customTime",
    "temporaryHold",
    "eventBasedHold",
];
const MAX_COMPOSE: usize = 32;

pub fn error(kind: ErrorKind, status: u16, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_status(status)
}

fn no_object(bucket: &str, name: &str) -> CloudError {
    error(
        ErrorKind::NotFound,
        404,
        format!("No such object: {bucket}/{name}"),
    )
}

fn failed() -> CloudError {
    error(
        ErrorKind::InvalidArgument,
        412,
        "At least one of the pre-conditions you specified did not hold.",
    )
    .with_code("FAILED_PRECONDITION")
}

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, 400, msg)
}

pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The request with its body decompressed (see `uploads::decompressed`).
fn decompressed(input: &OpInput) -> Result<Cow<'_, OpInput>, CloudError> {
    if !input.path.starts_with("/upload/") || header(input, xml::HEADER).is_some() {
        return Ok(Cow::Borrowed(input));
    }
    let resumable = input.query("uploadType") == Some("resumable");
    let raw = uploads::decompressed(&input.headers, resumable, &input.raw)
        .map_err(|e| invalid(format!("The request body could not be decompressed: {e}")))?;
    Ok(match raw {
        Cow::Borrowed(_) => Cow::Borrowed(input),
        Cow::Owned(raw) => {
            let mut input = input.clone();
            input.raw = raw.into();
            Cow::Owned(input)
        }
    })
}

/// The JSON part and the media part of a `multipart/related` upload.
fn multipart(input: &OpInput) -> Option<(Value, Vec<u8>, Option<String>)> {
    let parts = uploads::multipart(&input.headers, &input.raw)?;
    Some((
        serde_json::from_slice(parts.metadata).ok()?,
        parts.media.to_vec(),
        parts.media_type,
    ))
}

/// The metadata an XML API upload carries in its headers, once its checksum agrees.
fn xml_fields(input: &OpInput) -> Result<Value, CloudError> {
    let md5 = B64.encode(hash::md5(&input.raw));
    let crc32c = B64.encode(hash::crc32c(&input.raw).to_be_bytes());
    let mut fields = Map::new();
    let mut metadata = Map::new();
    for (name, value) in &input.headers {
        let name = name.to_ascii_lowercase();
        if let Some(key) = name.strip_prefix("x-goog-meta-") {
            metadata.insert(key.to_string(), json!(value));
            continue;
        }
        let field = match name.as_str() {
            "content-md5" if value.trim() != md5 => return Err(bad_digest()),
            "x-goog-hash" => {
                let wrong = value.split(',').any(|h| match h.trim().split_once('=') {
                    Some(("md5", v)) => v != md5,
                    Some(("crc32c", v)) => v != crc32c,
                    _ => false,
                });
                if wrong {
                    return Err(bad_digest());
                }
                continue;
            }
            "content-type" => "contentType",
            "content-encoding" => "contentEncoding",
            "content-language" => "contentLanguage",
            "content-disposition" => "contentDisposition",
            "cache-control" => "cacheControl",
            "x-goog-storage-class" => "storageClass",
            _ => continue,
        };
        fields.insert(field.into(), json!(value));
    }
    if !metadata.is_empty() {
        fields.insert("metadata".into(), Value::Object(metadata));
    }
    Ok(Value::Object(fields))
}

fn bad_digest() -> CloudError {
    invalid("The Content-MD5 or checksum you specified did not match what we received.")
        .with_code("BadDigest")
}

/// A signed URL names when it was made and how long it lasts.
fn check_expiry(input: &OpInput, now: OffsetDateTime) -> Result<(), CloudError> {
    let (Some(date), Some(expires)) = (input.query("X-Goog-Date"), input.query("X-Goog-Expires"))
    else {
        return match input.query("X-Goog-Algorithm") {
            Some(_) => Err(invalid("A signed URL needs X-Goog-Date and X-Goog-Expires")
                .with_code("AuthorizationQueryParametersError")),
            None => Ok(()),
        };
    };
    let signed = time::PrimitiveDateTime::parse(
        date,
        time::macros::format_description!("[year][month][day]T[hour][minute][second]Z"),
    );
    let lasts = expires
        .parse::<i64>()
        .ok()
        .filter(|s| (0..=604_800).contains(s));
    let (Ok(signed), Some(lasts)) = (signed, lasts) else {
        return Err(invalid("Invalid X-Goog-Date or X-Goog-Expires")
            .with_code("AuthorizationQueryParametersError"));
    };
    if signed.assume_utc() + time::Duration::seconds(lasts) < now {
        return Err(invalid("Request has expired").with_code("ExpiredToken"));
    }
    Ok(())
}

/// `null`, or a retention with every field cleared.
fn no_retention(v: &Value) -> bool {
    v.is_null()
        || v.as_object()
            .is_some_and(|o| o.values().all(Value::is_null))
}

fn query_u64(input: &OpInput, name: &str) -> Result<Option<u64>, CloudError> {
    input
        .query(name)
        .map(|v| {
            v.parse::<u64>()
                .map_err(|_| invalid(format!("Invalid argument for {name}")))
        })
        .transpose()
}

fn metageneration(v: &Version) -> u64 {
    v.meta["metageneration"]
        .as_str()
        .and_then(|m| m.parse().ok())
        .unwrap_or(1)
}

/// `if[Source]Generation[Not]Match` and `if[Source]Metageneration[Not]Match`.
struct Preconditions {
    generation: Option<u64>,
    not_generation: Option<u64>,
    metageneration: Option<u64>,
    not_metageneration: Option<u64>,
}

impl Preconditions {
    fn of(input: &OpInput, source: bool) -> Result<Self, CloudError> {
        let p = if source { "ifSource" } else { "if" };
        Ok(Preconditions {
            generation: query_u64(input, &format!("{p}GenerationMatch"))?,
            not_generation: query_u64(input, &format!("{p}GenerationNotMatch"))?,
            metageneration: query_u64(input, &format!("{p}MetagenerationMatch"))?,
            not_metageneration: query_u64(input, &format!("{p}MetagenerationNotMatch"))?,
        })
    }

    /// Checks against an existing version: `Err(true)` is 304 (reads only), `Err(false)` 412.
    fn check(&self, v: Option<&Version>, read: bool) -> Result<(), bool> {
        let gen = v.map(|v| v.id.parse::<u64>().unwrap_or(0)).unwrap_or(0);
        let meta = v.map(metageneration);
        if self.generation.is_some_and(|g| g != gen) {
            return Err(false);
        }
        if self.metageneration.is_some() && (meta.is_none() || self.metageneration != meta) {
            return Err(false);
        }
        if self.not_generation.is_some_and(|g| g == gen)
            || (self.not_metageneration.is_some() && self.not_metageneration == meta)
        {
            return Err(read);
        }
        Ok(())
    }

    /// The generation conditions as the engine's ETag conditions, checked under its lock.
    fn engine(&self) -> Conditions {
        Conditions {
            if_match: self.generation.filter(|g| *g != 0).map(|g| g.to_string()),
            if_none_match: match (self.generation, self.not_generation) {
                (Some(0), _) => Some("*".into()),
                (_, Some(g)) => Some(g.to_string()),
                _ => None,
            },
            ..Default::default()
        }
    }
}

pub struct Objects {
    engine: ObjectEngine,
    legacy: CrudEngine,
    host: Host,
}

pub struct Bucket {
    pub name: String,
    pub versioning: bool,
    pub storage_class: Value,
    pub notifications: Vec<Value>,
    pub lifecycle: Vec<Value>,
    /// Zero when soft delete is off.
    pub soft_delete_seconds: i64,
    pub retention_seconds: Option<i64>,
    pub default_event_based_hold: bool,
    pub object_retention: bool,
    pub uniform: bool,
    pub project_number: String,
    pub default_object_acl: Vec<Value>,
}

impl Bucket {
    fn key(&self) -> String {
        format!("gcs/{}", self.name)
    }

    fn versioning(&self) -> Versioning {
        if self.versioning {
            Versioning::Enabled
        } else {
            Versioning::Unversioned
        }
    }
}

impl Objects {
    pub fn new(host: &Host) -> Self {
        Objects {
            engine: ObjectEngine::new(host),
            legacy: CrudEngine::new(host),
            host: host.clone(),
        }
    }

    fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    pub(crate) fn clock_now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    pub(crate) fn host(&self) -> &Host {
        &self.host
    }

    /// Applies the bucket's lifecycle rules, notifying for each object version they delete.
    fn sweep(&self, ctx: &RequestContext, b: &Bucket) {
        if b.lifecycle.is_empty() {
            return;
        }
        let hit = std::cell::RefCell::new(Vec::new());
        let now = self.clock_now();
        let expired = self
            .engine
            .expire(&ctx.sandbox, &b.key(), b.versioning(), |c| {
                let yes = crate::events::expires(&b.lifecycle, c)
                    && (guard::removable(b, c.key, c.version, now).is_ok()
                        || (c.current && b.versioning));
                if yes && !c.version.delete_marker {
                    let at = c.noncurrent_since;
                    hit.borrow_mut()
                        .push((c.key.to_string(), c.version.clone(), c.current, at));
                }
                yes
            });
        if expired.is_err() {
            return;
        }
        for (name, v, current, at) in hit.into_inner() {
            let archived = current && b.versioning;
            let event = if archived {
                "OBJECT_ARCHIVE"
            } else {
                "OBJECT_DELETE"
            };
            let when = if archived { Some(self.clock_now()) } else { at };
            if !archived {
                self.soft_delete(ctx, b, &name, &v);
            }
            let res = self.view(ctx, b, &name, &v, when);
            self.notify(ctx, b, event, &name, &res, &[]);
            self.drop_bare_markers(ctx, b, &name);
        }
    }

    /// Microseconds since the epoch, above every generation the key has had.
    fn generation(&self, ctx: &RequestContext, b: &Bucket, name: &str) -> String {
        let now = (self.host.clock.now().unix_timestamp_nanos() / 1000) as u64;
        let last = self
            .engine
            .entry(&ctx.sandbox, &b.key(), name)
            .into_iter()
            .flat_map(|e| e.versions)
            .filter_map(|v| v.id.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        now.max(last + 1).to_string()
    }

    /// Objects kept as CRUD records by earlier releases move into the object engine.
    fn adopt_legacy(&self, ctx: &RequestContext, b: &Bucket) {
        let parent = format!("{}/", b.name);
        for r in self.legacy.list(&ctx.sandbox, LEGACY, &parent) {
            if r.parent != parent {
                continue;
            }
            let o = &r.body;
            let gen = o["generation"].as_str().unwrap_or("1").to_string();
            let mut meta = o.clone();
            if let Some(m) = meta.as_object_mut() {
                for f in [
                    "data",
                    "generation",
                    "name",
                    "bucket",
                    "size",
                    "kind",
                    "id",
                    "selfLink",
                    "mediaLink",
                ] {
                    m.remove(f);
                }
            }
            let modified = o["updated"]
                .as_str()
                .and_then(|t| {
                    OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
                })
                .unwrap_or_else(|| self.host.clock.now());
            let entry = Entry {
                versions: vec![Version {
                    id: gen.clone(),
                    delete_marker: false,
                    etag: gen,
                    data: B64
                        .decode(o["data"].as_str().unwrap_or_default())
                        .unwrap_or_default(),
                    modified,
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

    /// Version `gen` (or the live one) and its JSON resource, for a caller already authorized.
    pub(crate) fn resource(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        gen: Option<&str>,
    ) -> Result<(Version, Value), CloudError> {
        let v = self.version(ctx, b, name, gen)?;
        let view = self.view(ctx, b, name, &v, None);
        Ok((v, view))
    }

    /// A resumable upload session's data so far.
    pub(crate) fn upload(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        id: &str,
    ) -> Result<Upload, CloudError> {
        self.engine
            .upload(&ctx.sandbox, &b.key(), id)
            .map_err(|_| error(ErrorKind::NotFound, 404, "No such upload session"))
    }

    /// Adds `chunk` to a session holding exactly `at` bytes, as a `PUT` of that range would.
    pub(crate) fn append(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        id: &str,
        at: u64,
        chunk: Vec<u8>,
    ) -> Result<(), CloudError> {
        static APPEND: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = APPEND.lock();
        let up = self.upload(ctx, b, id)?;
        if received(&up) != at {
            return Err(error(
                ErrorKind::Conflict,
                409,
                "The upload was written to concurrently",
            ));
        }
        let n = up.parts.keys().max().copied().unwrap_or(0) + 1;
        self.engine
            .put_part(&ctx.sandbox, &b.key(), id, n, chunk, String::new())
            .map(|_| ())
            .map_err(|e| CloudError::internal(format!("{e:?}")))
    }

    pub(crate) fn abort(&self, ctx: &RequestContext, b: &Bucket, id: &str) {
        let _ = self.engine.abort_upload(&ctx.sandbox, &b.key(), id);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put_raw(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        data: Vec<u8>,
        meta: Value,
        id: String,
        versioning: Versioning,
    ) {
        let obj = NewObject {
            data,
            etag: id.clone(),
            meta,
            parts: Vec::new(),
            id: Some(id),
        };
        let _ = self.engine.put(
            &ctx.sandbox,
            bucket,
            key,
            obj,
            versioning,
            &Conditions::default(),
        );
    }

    pub(crate) fn raw_entries(&self, ctx: &RequestContext, bucket: &str) -> Vec<(String, Version)> {
        let q = ListQuery {
            max: usize::MAX,
            ..Default::default()
        };
        self.engine
            .list(&ctx.sandbox, bucket, &q)
            .items
            .into_iter()
            .map(|i| (i.key, i.version))
            .collect()
    }

    /// The live objects' names.
    pub(crate) fn names(&self, ctx: &RequestContext, b: &Bucket) -> Vec<String> {
        self.adopt_legacy(ctx, b);
        self.raw_entries(ctx, &b.key())
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    }

    pub fn is_empty(&self, ctx: &RequestContext, b: &Bucket) -> bool {
        self.adopt_legacy(ctx, b);
        self.engine.is_empty(&ctx.sandbox, &b.key())
    }

    pub(crate) fn purge_key(&self, ctx: &RequestContext, bucket: &str) {
        self.engine.purge(&ctx.sandbox, bucket);
    }

    pub fn purge(&self, ctx: &RequestContext, b: &Bucket) {
        self.engine.purge(&ctx.sandbox, &b.key());
    }

    /// The object resource for `v`; `deleted` is when a noncurrent version stopped being live.
    fn view(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        v: &Version,
        deleted: Option<OffsetDateTime>,
    ) -> Value {
        let enc = urlencode(name);
        let base = format!("{}/storage/v1", ctx.public_base_url);
        let mut o = v.meta.as_object().cloned().unwrap_or_default();
        let fixed = json!({
            "kind": "storage#object",
            "id": format!("{}/{name}/{}", b.name, v.id),
            "selfLink": format!("{base}/b/{}/o/{enc}", b.name),
            "mediaLink": format!("{}/download/storage/v1/b/{}/o/{enc}?generation={}&alt=media", ctx.public_base_url, b.name, v.id),
            "name": name,
            "bucket": b.name,
            "generation": v.id,
            "size": v.size().to_string(),
        });
        for (k, val) in fixed.as_object().into_iter().flatten() {
            o.insert(k.clone(), val.clone());
        }
        if let Some(until) = guard::retained_until(b, v) {
            o.insert("retentionExpirationTime".into(), json!(ts(until)));
        }
        o.remove("retentionStartTime");
        o.remove("acl");
        o.remove("owner");
        if let Some(t) = deleted {
            o.insert("timeDeleted".into(), json!(ts(t)));
        }
        Value::Object(o)
    }

    /// The ACL of `v`; objects written before ACLs were kept have the bucket's default.
    fn acl_of(b: &Bucket, v: &Version) -> Vec<Value> {
        v.meta["acl"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| b.default_object_acl.clone())
    }

    fn acl_resource(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        v: &Version,
        e: &Value,
    ) -> Value {
        let entity = e["entity"].as_str().unwrap_or_default();
        let on = json!({
            "id": format!("{}/{name}/{}/{entity}", b.name, v.id),
            "selfLink": format!(
                "{}/storage/v1/b/{}/o/{}/acl/{}",
                ctx.public_base_url, b.name, urlencode(name), urlencode(entity)
            ),
            "bucket": b.name,
            "object": name,
            "generation": v.id,
        });
        acl::resource(e, on.as_object().unwrap_or(&Map::new()))
    }

    /// Adds `acl` and `owner` of a full projection.
    fn add_acl(&self, ctx: &RequestContext, b: &Bucket, name: &str, v: &Version, res: &mut Value) {
        if b.uniform {
            return;
        }
        let list: Vec<Value> = Self::acl_of(b, v)
            .iter()
            .map(|e| self.acl_resource(ctx, b, name, v, e))
            .collect();
        res["acl"] = json!(list);
        if let Some(owner) = v.meta.get("owner") {
            res["owner"] = owner.clone();
        }
    }

    /// `objectAccessControls.*`.
    pub(crate) fn access_controls(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.adopt_legacy(ctx, b);
        let verb = op.rsplit('.').next().unwrap_or_default();
        acl::refuse_uniform(
            b.uniform,
            match verb {
                "get" | "list" => "get",
                "insert" => "insert",
                "delete" => "delete",
                _ => "update",
            },
        )?;
        let name = input.param("object").unwrap_or_default();
        let gen = input.query("generation").filter(|g| !g.is_empty());
        let v = self.version(ctx, b, name, gen)?;
        let mut list = Self::acl_of(b, &v);
        let entity = input.param("entity").map(acl::entity).transpose()?;
        let at = |list: &[Value]| {
            list.iter()
                .position(|e| e["entity"].as_str() == entity.as_deref())
        };
        let owner = v.meta.pointer("/owner/entity").and_then(Value::as_str);
        let changed = match verb {
            "list" => {
                let items: Vec<Value> = list
                    .iter()
                    .map(|e| self.acl_resource(ctx, b, name, &v, e))
                    .collect();
                return Ok(OpOutput::json(
                    json!({"kind": "storage#objectAccessControls", "items": items}),
                ));
            }
            "get" => {
                let e = &list[at(&list).ok_or_else(acl::not_found)?];
                return Ok(OpOutput::json(self.acl_resource(ctx, b, name, &v, e)));
            }
            "insert" => {
                let new = acl::entry(&input.body)?;
                acl::put(&mut list, new.clone());
                Some(new)
            }
            "patch" | "update" => {
                let i = at(&list).ok_or_else(acl::not_found)?;
                let mut new = list[i].clone();
                if let Some(role) = input.body.get("role").filter(|r| !r.is_null()) {
                    new["role"] = role.clone();
                }
                let new = acl::entry(&new)?;
                list[i] = new.clone();
                Some(new)
            }
            _ => {
                list.remove(at(&list).ok_or_else(acl::not_found)?);
                None
            }
        };
        let owner_kept = owner.is_none_or(|o| {
            list.iter()
                .any(|e| e["entity"] == o && e["role"] == "OWNER")
        });
        if !owner_kept {
            return Err(invalid("The object's owner keeps OWNER access."));
        }
        let now = self.now();
        let v = self
            .engine
            .update_meta(&ctx.sandbox, &b.key(), name, Some(&v.id), |m| {
                m["acl"] = json!(list);
                m["metageneration"] = json!((metageneration_of(m) + 1).to_string());
                m["updated"] = json!(now);
            })
            .map_err(|_| no_object(&b.name, name))?;
        let res = self.view(ctx, b, name, &v, None);
        self.notify(ctx, b, "OBJECT_METADATA_UPDATE", name, &res, &[]);
        Ok(match changed {
            Some(e) => OpOutput::json(self.acl_resource(ctx, b, name, &v, &e)),
            None => OpOutput::empty(204),
        })
    }

    fn version(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        gen: Option<&str>,
    ) -> Result<Version, CloudError> {
        self.engine
            .get(&ctx.sandbox, &b.key(), name, gen)
            .map_err(|_| no_object(&b.name, name))
    }

    /// Adds a line to an object a log sink writes, creating it at the first.
    pub(crate) fn append_line(
        &self,
        ctx: &RequestContext,
        mut b: Bucket,
        name: &str,
        line: &str,
    ) -> Result<(), CloudError> {
        static APPEND: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = APPEND.lock();
        let mut data = self
            .engine
            .get(&ctx.sandbox, &b.key(), name, None)
            .map(|v| v.data)
            .unwrap_or_default();
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');
        // Appending is not a deletion of what was there.
        b.soft_delete_seconds = 0;
        b.retention_seconds = None;
        b.default_event_based_hold = false;
        let pre = Preconditions {
            generation: None,
            not_generation: None,
            metageneration: None,
            not_metageneration: None,
        };
        let fields = json!({"contentType": "application/json"});
        self.write(ctx, &b, name, data, &fields, &pre, None)
            .map(drop)
    }

    /// Stores `data` as a new generation of `name`, after the request's preconditions.
    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        data: Vec<u8>,
        fields: &Value,
        pre: &Preconditions,
        component_count: Option<u64>,
    ) -> Result<Version, CloudError> {
        if name.is_empty() {
            return Err(invalid("Required: object name"));
        }
        if pre.metageneration.is_some() || pre.not_metageneration.is_some() {
            let current = self.engine.get(&ctx.sandbox, &b.key(), name, None).ok();
            pre.check(current.as_ref(), false).map_err(|_| failed())?;
        }
        let now = self.now();
        let mut meta = Map::new();
        for f in OBJECT_FIELDS {
            if let Some(v) = fields.get(f).filter(|v| !v.is_null()) {
                meta.insert(f.into(), v.clone());
            }
        }
        meta.entry("contentType")
            .or_insert(json!("application/octet-stream"));
        meta.entry("storageClass")
            .or_insert(b.storage_class.clone());
        meta.insert("metageneration".into(), json!("1"));
        meta.insert(
            "crc32c".into(),
            json!(B64.encode(hash::crc32c(&data).to_be_bytes())),
        );
        match component_count {
            Some(n) => {
                meta.insert("componentCount".into(), json!(n));
            }
            None => {
                meta.insert("md5Hash".into(), json!(B64.encode(hash::md5(&data))));
            }
        }
        meta.insert("etag".into(), json!(B64.encode(self.host.ids.hex(8))));
        meta.insert("timeCreated".into(), json!(now));
        meta.insert("updated".into(), json!(now));
        meta.insert("timeStorageClassUpdated".into(), json!(now));
        if b.default_event_based_hold {
            meta.entry("eventBasedHold").or_insert(json!(true));
        }
        if let Some(r) = meta.get("retention") {
            self.check_retention(b, &Value::Null, r, false)?;
        }
        let mut list = match fields.get("acl").filter(|a| !a.is_null()) {
            Some(a) => acl::list(a)?,
            None => b.default_object_acl.clone(),
        };
        if let Some(owner) = acl::caller(ctx) {
            acl::put(&mut list, json!({"entity": owner, "role": "OWNER"}));
            meta.insert("owner".into(), json!({"entity": owner}));
        }
        meta.insert("acl".into(), json!(list));
        let gen = self.generation(ctx, b, name);
        let previous = self.engine.get(&ctx.sandbox, &b.key(), name, None).ok();
        if let Some(old) = previous.as_ref().filter(|_| !b.versioning) {
            guard::removable(b, name, old, self.clock_now())?;
        }
        let obj = NewObject {
            data,
            etag: gen.clone(),
            meta: Value::Object(meta),
            parts: Vec::new(),
            id: Some(gen),
        };
        let v = self
            .engine
            .put(
                &ctx.sandbox,
                &b.key(),
                name,
                obj,
                b.versioning(),
                &pre.engine(),
            )
            .map_err(|e| match e {
                ObjectError::Precondition(_) => failed(),
                e => CloudError::internal(format!("{e:?}")),
            })?;
        let mut extra = Vec::new();
        if let Some(old) = &previous {
            let (event, when) = if b.versioning {
                ("OBJECT_ARCHIVE", Some(v.modified))
            } else {
                ("OBJECT_DELETE", None)
            };
            if !b.versioning {
                self.soft_delete(ctx, b, name, old);
            }
            let res = self.view(ctx, b, name, old, when);
            self.notify(
                ctx,
                b,
                event,
                name,
                &res,
                &[("overwrittenByGeneration", v.id.clone())],
            );
            extra.push(("overwroteGeneration", old.id.clone()));
        }
        let res = self.view(ctx, b, name, &v, None);
        self.notify(ctx, b, "OBJECT_FINALIZE", name, &res, &extra);
        Ok(v)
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
        let name = input.param("object").unwrap_or_default().to_string();
        let gen = input.query("generation").filter(|g| !g.is_empty());
        let from_xml = header(input, xml::HEADER).is_some();
        if from_xml {
            check_expiry(input, self.clock_now())?;
        }
        if matches!(op, "objects.get" | "objects.list") && crate::flag(input, "softDeleted") {
            return self.soft_read(ctx, b, input);
        }
        match op {
            "objects.insert" | "objects.insert.media" => self.insert(ctx, b, input),
            "objects.insert.resumable" => self.resumable(ctx, b, input),
            "objects.get" | "objects.download" => {
                let v = self.version(ctx, b, &name, gen)?;
                match Preconditions::of(input, false)?.check(Some(&v), true) {
                    Ok(()) => {}
                    Err(true) => return Ok(OpOutput::empty(304)),
                    Err(false) => return Err(failed()),
                }
                if op == "objects.download" || input.query("alt") == Some("media") {
                    let modified = v.modified;
                    let mut out = self.media(input, v)?;
                    if from_xml {
                        xml_response(input, modified, &mut out);
                    }
                    return Ok(out);
                }
                let mut res = self.view(ctx, b, &name, &v, None);
                if input.query("projection") == Some("full") {
                    self.add_acl(ctx, b, &name, &v, &mut res);
                }
                Ok(OpOutput::json(res))
            }
            "objects.patch" | "objects.update" => {
                let current = self.version(ctx, b, &name, gen)?;
                Preconditions::of(input, false)?
                    .check(Some(&current), false)
                    .map_err(|_| failed())?;
                let now = self.now();
                let replace = op == "objects.update";
                let mut body = input.body.clone();
                if body.is_null() {
                    body = json!({});
                }
                acl::requested(
                    &mut body,
                    input,
                    "predefinedAcl",
                    b.uniform,
                    &b.project_number,
                )?;
                let body = &body;
                if let Some(r) = body.get("retention") {
                    let unlock = crate::flag(input, "overrideUnlockedRetention");
                    self.check_retention(b, &current.meta["retention"], r, unlock)?;
                }
                let released = current.meta["eventBasedHold"] == json!(true)
                    && body["eventBasedHold"] == json!(false);
                let v = self
                    .engine
                    .update_meta(&ctx.sandbox, &b.key(), &name, Some(&current.id), |m| {
                        for f in OBJECT_FIELDS {
                            match body.get(f) {
                                Some(v) if f == "retention" && no_retention(v) => {
                                    m.as_object_mut().map(|o| o.remove(f));
                                }
                                Some(Value::Null) => {
                                    m.as_object_mut().map(|o| o.remove(f));
                                }
                                Some(Value::Object(new)) if f == "metadata" && !replace => {
                                    let meta =
                                        m["metadata"].as_object().cloned().unwrap_or_default();
                                    let mut meta = meta;
                                    for (k, v) in new {
                                        if v.is_null() {
                                            meta.remove(k);
                                        } else {
                                            meta.insert(k.clone(), v.clone());
                                        }
                                    }
                                    m["metadata"] = Value::Object(meta);
                                }
                                Some(v) => m[f] = v.clone(),
                                None if replace
                                    && !matches!(
                                        f,
                                        "contentType" | "storageClass" | "retention"
                                    ) =>
                                {
                                    m.as_object_mut().map(|o| o.remove(f));
                                }
                                None => {}
                            }
                        }
                        if let Some(a) = body.get("acl").filter(|a| !a.is_null()) {
                            let mut list = a.as_array().cloned().unwrap_or_default();
                            if let Some(owner) = m.pointer("/owner/entity") {
                                acl::put(&mut list, json!({"entity": owner, "role": "OWNER"}));
                            }
                            m["acl"] = Value::Array(list);
                        }
                        if released {
                            m["retentionStartTime"] = json!(now);
                        }
                        let next = metageneration_of(m) + 1;
                        m["metageneration"] = json!(next.to_string());
                        m["updated"] = json!(now);
                    })
                    .map_err(|_| no_object(&b.name, &name))?;
                let res = self.view(ctx, b, &name, &v, None);
                self.notify(ctx, b, "OBJECT_METADATA_UPDATE", &name, &res, &[]);
                let mut res = res;
                if acl::full_projection(input, "acl") {
                    self.add_acl(ctx, b, &name, &v, &mut res);
                }
                Ok(OpOutput::json(res))
            }
            "objects.delete" => {
                let current = self.version(ctx, b, &name, gen)?;
                Preconditions::of(input, false)?
                    .check(Some(&current), false)
                    .map_err(|_| failed())?;
                let id = gen.map(|_| current.id.as_str());
                if id.is_some() || !b.versioning {
                    guard::removable(b, &name, &current, self.clock_now())?;
                    self.soft_delete(ctx, b, &name, &current);
                }
                self.engine
                    .delete(&ctx.sandbox, &b.key(), &name, id, b.versioning())
                    .map_err(|e| CloudError::internal(format!("{e:?}")))?;
                self.drop_bare_markers(ctx, b, &name);
                let archived = b.versioning && gen.is_none();
                let event = if archived {
                    "OBJECT_ARCHIVE"
                } else {
                    "OBJECT_DELETE"
                };
                let res = self.view(ctx, b, &name, &current, archived.then(|| self.clock_now()));
                self.notify(ctx, b, event, &name, &res, &[]);
                Ok(OpOutput::empty(204))
            }
            "objects.list" => self.list(ctx, b, input),
            _ => Err(CloudError::not_implemented("storage", op)),
        }
    }

    /// A key left with only delete markers has no versions in Cloud Storage; forget it.
    fn drop_bare_markers(&self, ctx: &RequestContext, b: &Bucket, name: &str) {
        let Some(e) = self.engine.entry(&ctx.sandbox, &b.key(), name) else {
            return;
        };
        if e.versions.iter().all(|v| v.delete_marker) {
            for v in e.versions {
                let _ =
                    self.engine
                        .delete(&ctx.sandbox, &b.key(), name, Some(&v.id), b.versioning());
            }
        }
    }

    /// An object's retention may be set or extended; shortening or removing it needs the
    /// override, and a locked one cannot be.
    fn check_retention(
        &self,
        b: &Bucket,
        current: &Value,
        new: &Value,
        unlock: bool,
    ) -> Result<(), CloudError> {
        if !b.object_retention {
            return Err(invalid(
                "The bucket does not have object retention enabled.",
            ));
        }
        let parse = |v: &Value| {
            v["retainUntilTime"].as_str().and_then(|t| {
                OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
            })
        };
        let removing = no_retention(new);
        let until = parse(new);
        if !removing
            && (!matches!(new["mode"].as_str(), Some("Unlocked" | "Locked"))
                || until.is_none_or(|t| t <= self.clock_now()))
        {
            return Err(invalid(
                "Retention needs a mode of Unlocked or Locked and a retainUntilTime in the future.",
            ));
        }
        let Some(before) = parse(current).filter(|t| *t > self.clock_now()) else {
            return Ok(());
        };
        let weaker = until.is_none_or(|t| t < before);
        let locked = current["mode"] == "Locked";
        if locked && (weaker || new["mode"] != "Locked") {
            return Err(error(
                ErrorKind::AccessDenied,
                403,
                "A locked retention can only be extended.",
            ));
        }
        if weaker && !unlock {
            return Err(error(
                ErrorKind::AccessDenied,
                403,
                "Shortening or removing retention needs overrideUnlockedRetention=true.",
            ));
        }
        Ok(())
    }

    fn soft_version(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        generation: Option<&str>,
    ) -> Result<Version, CloudError> {
        let generation = generation.ok_or_else(|| invalid("Required parameter: generation"))?;
        self.soft_deleted(ctx, b)
            .into_iter()
            .find(|(n, v)| n == name && v.id == generation)
            .map(|(_, v)| v)
            .ok_or_else(|| no_object(&b.name, name))
    }

    /// Makes a soft-deleted generation live again, as a new generation.
    fn restore_version(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        v: &Version,
        pre: &Preconditions,
        keep_acl: bool,
    ) -> Result<Version, CloudError> {
        let mut fields = v.meta.clone();
        if let Some(o) = fields.as_object_mut() {
            o.remove("retention");
            if !keep_acl {
                o.remove("acl");
            }
        }
        self.write(ctx, b, name, v.data.clone(), &fields, pre, None)
    }

    /// `objects.restore` and `objects.bulkRestore`.
    pub(crate) fn restore(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        self.adopt_legacy(ctx, b);
        if let Some(name) = input.param("object") {
            let v = self.soft_version(ctx, b, name, input.query("generation"))?;
            let new = self.restore_version(
                ctx,
                b,
                name,
                &v,
                &Preconditions::of(input, false)?,
                crate::flag(input, "copySourceAcl"),
            )?;
            return Ok(self.view(ctx, b, name, &new, None));
        }
        let body = &input.body;
        if body["matchGlobs"].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(invalid("matchGlobs is not supported by this emulator."));
        }
        let within = |v: &Version| {
            let at = v.meta["softDeleteTime"].as_str().unwrap_or_default();
            body["softDeletedAfterTime"].as_str().is_none_or(|t| at > t)
                && body["softDeletedBeforeTime"]
                    .as_str()
                    .is_none_or(|t| at < t)
        };
        // The newest soft-deleted generation of each name.
        let mut latest = std::collections::BTreeMap::new();
        for (name, v) in self.soft_deleted(ctx, b) {
            if within(&v) {
                latest.insert(name, v);
            }
        }
        let overwrite = body["allowOverwrite"].as_bool() == Some(true);
        let mut restored = 0;
        for (name, v) in latest {
            if !overwrite && self.engine.get(&ctx.sandbox, &b.key(), &name, None).is_ok() {
                continue;
            }
            self.restore_version(
                ctx,
                b,
                &name,
                &v,
                &Preconditions::of(input, false)?,
                body["copySourceAcl"] == json!(true),
            )?;
            restored += 1;
        }
        Ok(json!({"totalRestored": restored}))
    }

    /// `objects.get` and `objects.list` with `softDeleted=true`.
    fn soft_read(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(name) = input.param("object") {
            if input.query("alt") == Some("media") {
                return Err(invalid("A soft-deleted object's data cannot be read."));
            }
            let v = self.soft_version(ctx, b, name, input.query("generation"))?;
            return Ok(OpOutput::json(self.view(ctx, b, name, &v, None)));
        }
        let prefix = input.query("prefix").unwrap_or_default();
        let max = query_u64(input, "maxResults")?.map_or(1000, |n| (n as usize).clamp(1, 1000));
        let all: Vec<Value> = self
            .soft_deleted(ctx, b)
            .into_iter()
            .filter(|(n, _)| n.starts_with(prefix))
            .map(|(n, v)| self.view(ctx, b, &n, &v, None))
            .collect();
        let start = input
            .query("pageToken")
            .and_then(|t| t.parse::<usize>().ok())
            .unwrap_or(0)
            .min(all.len());
        let end = start.saturating_add(max).min(all.len());
        let mut body = json!({"kind": "storage#objects", "items": all[start..end]});
        if end < all.len() {
            body["nextPageToken"] = json!(end.to_string());
        }
        Ok(OpOutput::json(body))
    }

    /// `objects.move`: the source disappears as the destination is written.
    pub(crate) fn rename(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        from: &str,
        to: &str,
        input: &OpInput,
    ) -> Result<Version, CloudError> {
        self.adopt_legacy(ctx, b);
        let v = self.version(ctx, b, from, input.query("sourceGeneration"))?;
        Preconditions::of(input, true)?
            .check(Some(&v), false)
            .map_err(|_| failed())?;
        if from == to {
            return Err(invalid("The source and destination must differ."));
        }
        guard::removable(b, from, &v, self.clock_now())?;
        let pre = Preconditions::of(input, false)?;
        let new = self.write(ctx, b, to, v.data.clone(), &v.meta, &pre, None)?;
        let id = b.versioning.then_some(v.id.as_str());
        self.engine
            .delete(&ctx.sandbox, &b.key(), from, id, b.versioning())
            .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        let res = self.view(ctx, b, from, &v, None);
        self.notify(ctx, b, "OBJECT_DELETE", from, &res, &[]);
        Ok(new)
    }

    pub(crate) fn resource_of(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        name: &str,
        v: &Version,
    ) -> Value {
        self.view(ctx, b, name, v, None)
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let input = &*decompressed(input)?;
        let from_xml = header(input, xml::HEADER).is_some();
        let (meta, data, media_type) = match multipart(input).filter(|_| !from_xml) {
            Some(parts) => parts,
            None if !input.path.starts_with("/upload/") => (input.body.clone(), Vec::new(), None),
            None if input.query("uploadType") == Some("resumable") => {
                return self.start_resumable(ctx, b, input)
            }
            None => (
                json!({}),
                input.raw.to_vec(),
                header(input, "content-type").map(str::to_string),
            ),
        };
        let mut fields = meta.clone();
        if from_xml {
            fields = xml_fields(input)?;
        }
        if fields.get("contentType").is_none_or(Value::is_null) {
            if let Some(t) = media_type {
                fields["contentType"] = json!(t);
            }
        }
        let name = meta["name"]
            .as_str()
            .or_else(|| input.query("name"))
            .unwrap_or_default()
            .to_string();
        let pre = Preconditions::of(input, false)?;
        acl::requested(
            &mut fields,
            input,
            "predefinedAcl",
            b.uniform,
            &b.project_number,
        )?;
        let v = self.write(ctx, b, &name, data, &fields, &pre, None)?;
        let mut res = self.view(ctx, b, &name, &v, None);
        if acl::full_projection(input, "acl") || input.query("predefinedAcl").is_some() {
            self.add_acl(ctx, b, &name, &v, &mut res);
        }
        Ok(OpOutput::json(res))
    }

    /// `uploadType=resumable`: the metadata is the JSON body; the data follows in `PUT`s to the
    /// session URI returned in `Location`.
    fn start_resumable(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut meta: Value = if input.raw.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&input.raw).map_err(|e| invalid(format!("Invalid JSON: {e}")))?
        };
        let name = meta["name"]
            .as_str()
            .or_else(|| input.query("name"))
            .unwrap_or_default()
            .to_string();
        if name.is_empty() {
            return Err(invalid("Required: object name"));
        }
        acl::requested(
            &mut meta,
            input,
            "predefinedAcl",
            b.uniform,
            &b.project_number,
        )?;
        if meta.get("contentType").is_none_or(Value::is_null) {
            if let Some(t) = header(input, "x-upload-content-type") {
                meta["contentType"] = json!(t);
            }
        }
        let pre: Map<String, Value> = [
            "ifGenerationMatch",
            "ifGenerationNotMatch",
            "ifMetagenerationMatch",
            "ifMetagenerationNotMatch",
        ]
        .into_iter()
        .filter_map(|q| input.query(q).map(|v| (q.to_string(), json!(v))))
        .collect();
        let up = self
            .engine
            .create_upload(
                &ctx.sandbox,
                &b.key(),
                &name,
                json!({"fields": meta, "preconditions": pre}),
            )
            .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        let location = format!(
            "{}/upload/storage/v1/b/{}/o?uploadType=resumable&upload_id={}",
            ctx.public_base_url, b.name, up.id
        );
        Ok(OpOutput::empty(200).with_header("location", location))
    }

    /// A chunk (`Content-Range: bytes a-b/total|*`), a status query (`bytes */total`) or the
    /// whole data. Answers `308` with the persisted `Range` until the object is complete.
    fn resumable(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.query("upload_id").unwrap_or_default();
        let sb = &ctx.sandbox;
        let up = self
            .engine
            .upload(sb, &b.key(), id)
            .map_err(|_| error(ErrorKind::NotFound, 404, "No such upload session"))?;
        let received: u64 = received(&up);
        let (start, total) = match header(input, "content-range") {
            None => (Some(0), Some(input.raw.len() as u64)),
            Some(r) => {
                let r = r.trim().strip_prefix("bytes ").unwrap_or(r);
                let (span, total) = r.split_once('/').unwrap_or((r, "*"));
                let start = span
                    .split_once('-')
                    .and_then(|(s, _)| s.parse::<u64>().ok());
                (start, total.parse::<u64>().ok())
            }
        };
        let mut received = received;
        if let Some(start) = start {
            if start > received {
                return Err(invalid("Content-Range does not continue the upload"));
            }
            let skip = (received - start) as usize;
            if skip < input.raw.len() {
                let chunk = input.raw[skip..].to_vec();
                received += chunk.len() as u64;
                let n = up.parts.keys().max().copied().unwrap_or(0) + 1;
                self.engine
                    .put_part(sb, &b.key(), id, n, chunk, String::new())
                    .map_err(|e| CloudError::internal(format!("{e:?}")))?;
            }
        }
        if total.is_none_or(|t| received < t) {
            let mut out = OpOutput::empty(308);
            if received > 0 {
                out = out.with_header("range", format!("bytes=0-{}", received - 1));
            }
            return Ok(out);
        }
        let up = self
            .engine
            .upload(sb, &b.key(), id)
            .map_err(|_| error(ErrorKind::NotFound, 404, "No such upload session"))?;
        let data: Vec<u8> = up
            .parts
            .values()
            .flat_map(|p| p.data.iter().copied())
            .collect();
        let pre = &up.meta["preconditions"];
        let q = |k: &str| pre[k].as_str().and_then(|v| v.parse().ok());
        let pre = Preconditions {
            generation: q("ifGenerationMatch"),
            not_generation: q("ifGenerationNotMatch"),
            metageneration: q("ifMetagenerationMatch"),
            not_metageneration: q("ifMetagenerationNotMatch"),
        };
        let result = self.write(ctx, b, &up.key, data, &up.meta["fields"], &pre, None);
        let _ = self.engine.abort_upload(sb, &b.key(), id);
        let v = result?;
        Ok(OpOutput::json(self.view(ctx, b, &up.key, &v, None)))
    }

    fn media(&self, input: &OpInput, v: Version) -> Result<OpOutput, CloudError> {
        let size = v.size();
        let range = parse_range(header(input, "range"), size).map_err(|_| {
            error(
                ErrorKind::InvalidArgument,
                416,
                "The requested range cannot be satisfied.",
            )
        })?;
        let m = &v.meta;
        let content_type = m["contentType"]
            .as_str()
            .unwrap_or("application/octet-stream")
            .to_string();
        let mut hashes = format!("crc32c={}", m["crc32c"].as_str().unwrap_or_default());
        if let Some(md5) = m["md5Hash"].as_str() {
            hashes.push_str(&format!(",md5={md5}"));
        }
        let mut out = OpOutput::empty(if range.is_some() { 206 } else { 200 })
            .with_header("x-goog-generation", v.id.clone())
            .with_header("x-goog-metageneration", metageneration(&v).to_string())
            .with_header("x-goog-hash", hashes)
            .with_header("x-goog-stored-content-length", size.to_string())
            .with_header(
                "x-goog-storage-class",
                m["storageClass"].as_str().unwrap_or("STANDARD"),
            )
            .with_header("etag", m["etag"].as_str().unwrap_or_default())
            .with_header("accept-ranges", "bytes");
        for (field, h) in [
            ("contentEncoding", "content-encoding"),
            ("contentDisposition", "content-disposition"),
            ("contentLanguage", "content-language"),
            ("cacheControl", "cache-control"),
        ] {
            if let Some(val) = m[field].as_str() {
                out = out.with_header(h, val);
            }
        }
        if let Some(enc) = m["contentEncoding"].as_str() {
            out = out.with_header("x-goog-stored-content-encoding", enc);
        }
        let data = match range {
            Some((s, e)) => {
                out = out.with_header("content-range", format!("bytes {s}-{e}/{size}"));
                v.data[s as usize..=e as usize].to_vec()
            }
            None => v.data,
        };
        out.body = Body::Bytes {
            content_type,
            data: data.into(),
        };
        Ok(out)
    }

    /// `objects.copy` and `objects.rewrite`: the source is read whole, the body's fields
    /// override its metadata.
    pub fn copy(
        &self,
        ctx: &RequestContext,
        op: &str,
        src: &Bucket,
        dst: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.adopt_legacy(ctx, src);
        self.adopt_legacy(ctx, dst);
        let src_name = input.param("sourceObject").unwrap_or_default();
        let dst_name = input.param("destinationObject").unwrap_or_default();
        let v = self.version(ctx, src, src_name, input.query("sourceGeneration"))?;
        Preconditions::of(input, true)?
            .check(Some(&v), false)
            .map_err(|_| failed())?;
        let mut fields = v.meta.clone();
        if let Some(o) = fields.as_object_mut() {
            o.remove("acl");
        }
        for (k, val) in input.body.as_object().into_iter().flatten() {
            fields[k] = val.clone();
        }
        if let Some(class) = input.body.get("storageClass") {
            fields["storageClass"] = class.clone();
        }
        let pre = Preconditions::of(input, false)?;
        acl::requested(
            &mut fields,
            input,
            "destinationPredefinedAcl",
            dst.uniform,
            &dst.project_number,
        )?;
        let out = self.write(ctx, dst, dst_name, v.data.clone(), &fields, &pre, None)?;
        let mut resource = self.view(ctx, dst, dst_name, &out, None);
        if acl::full_projection(input, "acl") {
            self.add_acl(ctx, dst, dst_name, &out, &mut resource);
        }
        if op == "objects.rewrite" {
            return Ok(OpOutput::json(json!({
                "kind": "storage#rewriteResponse",
                "totalBytesRewritten": out.size().to_string(),
                "objectSize": out.size().to_string(),
                "done": true,
                "resource": resource,
            })));
        }
        Ok(OpOutput::json(resource))
    }

    pub fn compose(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.adopt_legacy(ctx, b);
        let name = input.param("destinationObject").unwrap_or_default();
        let sources = input.body["sourceObjects"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if sources.is_empty() || sources.len() > MAX_COMPOSE {
            return Err(invalid(format!(
                "The number of source components provided ({}) must be between 1 and {MAX_COMPOSE}.",
                sources.len()
            )));
        }
        let mut data = Vec::new();
        let mut components = 0;
        for s in &sources {
            let sname = s["name"].as_str().unwrap_or_default();
            let generation = s["generation"]
                .as_str()
                .map(str::to_string)
                .or_else(|| s["generation"].as_u64().map(|g| g.to_string()));
            let v = self.version(ctx, b, sname, generation.as_deref())?;
            let want = s
                .pointer("/objectPreconditions/ifGenerationMatch")
                .and_then(|g| {
                    g.as_str()
                        .and_then(|g| g.parse::<u64>().ok())
                        .or_else(|| g.as_u64())
                });
            if want.is_some_and(|g| g.to_string() != v.id) {
                return Err(failed());
            }
            components += v.meta["componentCount"].as_u64().unwrap_or(1);
            data.extend_from_slice(&v.data);
        }
        let mut fields = input
            .body
            .get("destination")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let pre = Preconditions::of(input, false)?;
        acl::requested(
            &mut fields,
            input,
            "destinationPredefinedAcl",
            b.uniform,
            &b.project_number,
        )?;
        let v = self.write(ctx, b, name, data, &fields, &pre, Some(components))?;
        let mut res = self.view(ctx, b, name, &v, None);
        if input.query("projection") == Some("full") {
            self.add_acl(ctx, b, name, &v, &mut res);
        }
        Ok(OpOutput::json(res))
    }

    fn list(
        &self,
        ctx: &RequestContext,
        b: &Bucket,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let max = match query_u64(input, "maxResults")? {
            Some(0) | None => 1000,
            Some(n) => (n as usize).min(1000),
        };
        let versions = input
            .query("versions")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let prefix = input.query("prefix").unwrap_or_default();
        let delimiter = input.query("delimiter").filter(|d| !d.is_empty());
        let q = ListQuery {
            prefix,
            delimiter,
            max: usize::MAX,
            ..Default::default()
        };
        let l = if versions {
            self.engine.list_versions(&ctx.sandbox, &b.key(), &q)
        } else {
            self.engine.list(&ctx.sandbox, &b.key(), &q)
        };
        // Rows in order: (sort key, item); a version's timeDeleted is when the next newer one
        // (a later generation or a delete) was made.
        let mut rows: Vec<(String, String, Option<Value>)> = Vec::new();
        let mut newer: Option<(String, OffsetDateTime)> = None;
        for i in &l.items {
            let deleted = newer.as_ref().filter(|(k, _)| *k == i.key).map(|(_, t)| *t);
            newer = Some((i.key.clone(), i.version.modified));
            if i.version.delete_marker {
                continue;
            }
            let mut view = self.view(ctx, b, &i.key, &i.version, deleted);
            if input.query("projection") == Some("full") {
                self.add_acl(ctx, b, &i.key, &i.version, &mut view);
            }
            rows.push((i.key.clone(), i.version.id.clone(), Some(view)));
        }
        for p in &l.prefixes {
            rows.push((p.clone(), String::new(), None));
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let start = input.query("startOffset");
        let end = input.query("endOffset");
        let token = input
            .query("pageToken")
            .and_then(|t| B64.decode(t).ok())
            .and_then(|t| String::from_utf8(t).ok());
        let mut rows: Vec<_> = rows
            .into_iter()
            .filter(|r| start.is_none_or(|s| r.0.as_str() >= s))
            .filter(|r| end.is_none_or(|e| r.0.as_str() < e))
            .collect();
        if let Some(t) = token {
            let (tk, tg) = t.split_once('\n').unwrap_or((&t, ""));
            let at = rows
                .iter()
                .position(|r| r.0 == tk && r.1 == tg)
                .map(|i| i + 1)
                .unwrap_or_else(|| {
                    rows.iter()
                        .position(|r| r.0.as_str() > tk)
                        .unwrap_or(rows.len())
                });
            rows.drain(..at);
        }
        let more = rows.len() > max;
        rows.truncate(max);
        let include_trailing = input
            .query("includeTrailingDelimiter")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let mut items = Vec::new();
        let mut prefixes = Vec::new();
        for (key, _, item) in &rows {
            match item {
                Some(v) => items.push(v.clone()),
                None => {
                    prefixes.push(json!(key));
                    if include_trailing {
                        if let Ok(v) = self.engine.get(&ctx.sandbox, &b.key(), key, None) {
                            items.push(self.view(ctx, b, key, &v, None));
                        }
                    }
                }
            }
        }
        let mut body = json!({"kind": "storage#objects", "items": items});
        if !prefixes.is_empty() {
            body["prefixes"] = json!(prefixes);
        }
        if more {
            if let Some((k, g, _)) = rows.last() {
                body["nextPageToken"] = json!(B64.encode(format!("{k}\n{g}")));
            }
        }
        Ok(OpOutput::json(body))
    }
}

fn xml_response(input: &OpInput, modified: OffsetDateTime, out: &mut OpOutput) {
    let format = time::macros::format_description!(
        "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
    );
    if let Ok(date) = modified.to_offset(time::UtcOffset::UTC).format(format) {
        out.headers.push(("last-modified".into(), date));
    }
    if let (Some(kind), Body::Bytes { content_type, .. }) =
        (input.query("response-content-type"), &mut out.body)
    {
        *content_type = kind.to_string();
    }
    if let Some(value) = input.query("response-content-disposition") {
        out.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("content-disposition"));
        out.headers
            .push(("content-disposition".into(), value.to_string()));
    }
}

/// Bytes a resumable session holds.
pub(crate) fn received(up: &Upload) -> u64 {
    up.parts.values().map(|p| p.data.len() as u64).sum()
}

fn metageneration_of(m: &Value) -> u64 {
    m["metageneration"]
        .as_str()
        .and_then(|g| g.parse().ok())
        .unwrap_or(1)
}
