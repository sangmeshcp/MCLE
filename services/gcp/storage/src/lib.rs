#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_cloud_gcp::{hash, iam, ts};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const BUCKET: &str = "bucket";
const OBJECT: &str = "object";
const BASE: &str = "https://storage.googleapis.com/storage/v1";
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
/// Object metadata fields a client sets and Cloud Storage keeps as given.
const OBJECT_FIELDS: [&str; 7] = [
    "contentType",
    "contentEncoding",
    "contentLanguage",
    "contentDisposition",
    "cacheControl",
    "metadata",
    "storageClass",
];

/// Cloud Storage JSON API: buckets (names are global across projects), bucket IAM and objects.
pub struct Storage {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Storage {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn error(kind: ErrorKind, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg)
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The JSON part and the media part of a `multipart/related` upload.
fn multipart(input: &OpInput) -> Option<(Value, Vec<u8>, Option<String>)> {
    let ct = header(input, "content-type")?;
    let boundary = ct
        .split(';')
        .find_map(|p| p.trim().strip_prefix("boundary="))?
        .trim_matches('"');
    let delim = format!("--{boundary}");
    let raw = &input.raw[..];
    let mut parts = Vec::new();
    let mut rest = raw;
    while let Some(i) = find(rest, delim.as_bytes()) {
        rest = &rest[i + delim.len()..];
        if rest.starts_with(b"--") {
            break;
        }
        let end = find(rest, delim.as_bytes()).unwrap_or(rest.len());
        parts.push(&rest[..end]);
    }
    let split = |p: &[u8]| -> (String, Vec<u8>) {
        let p = p.strip_prefix(b"\r\n").unwrap_or(p);
        let sep = find(p, b"\r\n\r\n").unwrap_or(0);
        let head = String::from_utf8_lossy(&p[..sep]).to_string();
        let mut body = p[(sep + 4).min(p.len())..].to_vec();
        if body.ends_with(b"\r\n") {
            body.truncate(body.len() - 2);
        }
        (head, body)
    };
    let (_, meta) = split(parts.first()?);
    let (media_head, media) = split(parts.get(1)?);
    let media_type = media_head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("content-type")
            .then(|| v.trim().to_string())
    });
    Some((serde_json::from_slice(&meta).ok()?, media, media_type))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

impl Storage {
    fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    fn bucket(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, BUCKET, name)
            .ok_or_else(|| error(ErrorKind::NotFound, "The specified bucket does not exist."))
    }

    fn insert_bucket(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let name = input.body["name"]
            .as_str()
            .ok_or_else(|| error(ErrorKind::InvalidArgument, "Required"))?
            .to_string();
        let project = input
            .query("project")
            .unwrap_or(mcle_cloud_gcp::DEFAULT_PROJECT);
        let now = self.now();
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let location = b
            .get("location")
            .and_then(Value::as_str)
            .unwrap_or("US")
            .to_ascii_uppercase();
        let location_type = if location.contains('-') {
            "region"
        } else {
            "multi-region"
        };
        let defaults = json!({
            "kind": "storage#bucket",
            "id": name,
            "selfLink": format!("{BASE}/b/{name}"),
            "projectNumber": project_number(project),
            "metageneration": "1",
            "location": location,
            "locationType": location_type,
            "storageClass": "STANDARD",
            "rpo": "DEFAULT",
            "timeCreated": now,
            "updated": now,
            "iamConfiguration": {
                "bucketPolicyOnly": {"enabled": false},
                "uniformBucketLevelAccess": {"enabled": false},
                "publicAccessPrevention": "inherited",
            },
            "softDeletePolicy": {"retentionDurationSeconds": "604800", "effectiveTime": now},
        });
        b.insert("location".into(), json!(location));
        for (k, v) in defaults.as_object().into_iter().flatten() {
            b.entry(k.clone()).or_insert(v.clone());
        }
        b.insert("etag".into(), json!(self.host.ids.hex(8)));
        let t = CrudTarget {
            id: name.clone(),
            name,
            parent: format!("projects/{project}/buckets/"),
        };
        let rec = self
            .engine
            .create(&ctx.sandbox, BUCKET, &t, Value::Object(b))?
            .ok_or_else(|| {
                error(
                    ErrorKind::Conflict,
                    "Your previous request to create the named bucket succeeded and you already own it.",
                )
            })?;
        Ok(rec.body)
    }

    fn update_bucket(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
        replace: bool,
    ) -> Result<Value, CloudError> {
        let rec = self.bucket(ctx, name)?;
        let mut body = rec.body.clone();
        let src = input.body.as_object().cloned().unwrap_or_default();
        if let Some(dst) = body.as_object_mut() {
            if replace {
                for k in [
                    "labels",
                    "versioning",
                    "lifecycle",
                    "cors",
                    "website",
                    "logging",
                ] {
                    if !src.contains_key(k) {
                        dst.remove(k);
                    }
                }
            }
            for (k, v) in src {
                if v.is_null() {
                    dst.remove(&k);
                } else if k == "labels" && !replace {
                    let labels = dst.entry("labels").or_insert_with(|| json!({}));
                    for (lk, lv) in v.as_object().into_iter().flatten() {
                        if lv.is_null() {
                            labels.as_object_mut().map(|l| l.remove(lk));
                        } else {
                            labels[lk] = lv.clone();
                        }
                    }
                } else if !matches!(k.as_str(), "name" | "id" | "kind" | "projectNumber") {
                    dst.insert(k, v);
                }
            }
            let gen = dst["metageneration"]
                .as_str()
                .and_then(|g| g.parse::<u64>().ok())
                .unwrap_or(1);
            dst.insert("metageneration".into(), json!((gen + 1).to_string()));
            dst.insert("updated".into(), json!(self.now()));
            dst.insert("etag".into(), json!(self.host.ids.hex(8)));
        }
        Ok(self.engine.replace(&ctx.sandbox, rec, body)?.body)
    }

    fn objects(&self, ctx: &RequestContext, bucket: &str) -> Vec<CrudRecord> {
        let parent = format!("{bucket}/");
        self.engine
            .list(&ctx.sandbox, OBJECT, &parent)
            .into_iter()
            .filter(|r| r.parent == parent)
            .collect()
    }

    fn insert_object(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = self.bucket(ctx, bucket)?;
        let (meta, data, media_type) = match multipart(input) {
            Some(parts) => parts,
            None if !input.path.starts_with("/upload/") => (input.body.clone(), Vec::new(), None),
            None => (
                json!({"name": input.query("name")}),
                input.raw.to_vec(),
                header(input, "content-type").map(str::to_string),
            ),
        };
        let name = meta["name"]
            .as_str()
            .or_else(|| input.query("name"))
            .ok_or_else(|| error(ErrorKind::InvalidArgument, "Required"))?
            .to_string();
        let id = format!("{bucket}/{name}");
        let generation = self.host.clock.now().unix_timestamp_nanos() / 1000;
        let now = self.now();
        let mut body = Map::new();
        for f in OBJECT_FIELDS {
            if let Some(v) = meta.get(f).filter(|v| !v.is_null()) {
                body.insert(f.into(), v.clone());
            }
        }
        body.entry("contentType").or_insert(json!(
            media_type.unwrap_or_else(|| "application/octet-stream".into())
        ));
        body.entry("storageClass")
            .or_insert(b.body["storageClass"].clone());
        let enc = urlencode(&name);
        let extra = json!({
            "kind": "storage#object",
            "id": format!("{id}/{generation}"),
            "selfLink": format!("{BASE}/b/{bucket}/o/{enc}"),
            "mediaLink": format!("https://storage.googleapis.com/download/storage/v1/b/{bucket}/o/{enc}?generation={generation}&alt=media"),
            "name": name,
            "bucket": bucket,
            "generation": generation.to_string(),
            "metageneration": "1",
            "size": data.len().to_string(),
            "md5Hash": B64.encode(hash::md5(&data)),
            "crc32c": B64.encode(hash::crc32c(&data).to_be_bytes()),
            "etag": B64.encode(self.host.ids.hex(6)),
            "timeCreated": now,
            "updated": now,
            "timeStorageClassUpdated": now,
            "data": B64.encode(&data),
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            body.insert(k.clone(), v.clone());
        }
        let body = Value::Object(body);
        match self.engine.get(&ctx.sandbox, OBJECT, &id) {
            Some(r) => {
                self.engine.replace(&ctx.sandbox, r, body.clone())?;
            }
            None => {
                let t = CrudTarget {
                    id,
                    name,
                    parent: format!("{bucket}/"),
                };
                self.engine.create(&ctx.sandbox, OBJECT, &t, body.clone())?;
            }
        }
        Ok(object_view(&body))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let bucket = input.param("bucket").unwrap_or_default().to_string();
        let sb = &ctx.sandbox;
        Ok(OpOutput::json(match op {
            "buckets.insert" => self.insert_bucket(ctx, input)?,
            "buckets.get" => self.bucket(ctx, &bucket)?.body,
            "buckets.patch" => self.update_bucket(ctx, &bucket, input, false)?,
            "buckets.update" => self.update_bucket(ctx, &bucket, input, true)?,
            "buckets.list" => {
                let project = input.query("project").unwrap_or_default();
                let prefix = format!("projects/{project}/buckets/");
                let items: Vec<Value> = self
                    .engine
                    .list(sb, BUCKET, &prefix)
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"kind": "storage#buckets", "items": items})
            }
            "buckets.delete" => {
                let rec = self.bucket(ctx, &bucket)?;
                if !self.objects(ctx, &bucket).is_empty() {
                    return Err(error(
                        ErrorKind::Conflict,
                        "The bucket you tried to delete is not empty.",
                    ));
                }
                self.engine.delete(sb, BUCKET, &rec.id);
                return Ok(OpOutput::empty(204));
            }
            "buckets.getIamPolicy" | "buckets.setIamPolicy" => {
                self.bucket(ctx, &bucket)?;
                let resource = format!("projects/_/buckets/{bucket}");
                let mut policy = if op.ends_with("getIamPolicy") {
                    iam::get_policy(&self.host, sb, &resource)
                } else {
                    iam::set_policy(&self.host, sb, &resource, input.body.clone())?
                };
                policy["kind"] = json!("storage#policy");
                policy["resourceId"] = json!(resource);
                policy
            }
            "buckets.testIamPermissions" => {
                self.bucket(ctx, &bucket)?;
                let permissions: Vec<&str> = input
                    .query
                    .iter()
                    .filter(|(k, _)| k == "permissions")
                    .map(|(_, v)| v.as_str())
                    .collect();
                json!({"kind": "storage#testIamPermissionsResponse", "permissions": permissions})
            }
            "objects.insert" | "objects.insert.media" => self.insert_object(ctx, &bucket, input)?,
            "objects.list" => {
                self.bucket(ctx, &bucket)?;
                let prefix = input.query("prefix").unwrap_or_default();
                let mut items: Vec<Value> = self
                    .objects(ctx, &bucket)
                    .into_iter()
                    .filter(|r| r.name.starts_with(prefix))
                    .map(|r| object_view(&r.body))
                    .collect();
                items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                json!({"kind": "storage#objects", "items": items})
            }
            "objects.get" | "objects.patch" | "objects.delete" => {
                self.bucket(ctx, &bucket)?;
                let name = input.param("object").unwrap_or_default();
                let id = format!("{bucket}/{name}");
                let rec = self
                    .engine
                    .get(sb, OBJECT, &id)
                    .ok_or_else(|| error(ErrorKind::NotFound, format!("No such object: {id}")))?;
                match op {
                    "objects.delete" => {
                        self.engine.delete(sb, OBJECT, &id);
                        return Ok(OpOutput::empty(204));
                    }
                    "objects.patch" => {
                        let mut body = rec.body.clone();
                        for f in OBJECT_FIELDS {
                            if let Some(v) = input.body.get(f) {
                                body[f] = v.clone();
                            }
                        }
                        let gen = body["metageneration"]
                            .as_str()
                            .and_then(|g| g.parse::<u64>().ok())
                            .unwrap_or(1);
                        body["metageneration"] = json!((gen + 1).to_string());
                        body["updated"] = json!(self.now());
                        object_view(&self.engine.replace(sb, rec, body)?.body)
                    }
                    _ if input.query("alt") == Some("media") => {
                        let data = B64
                            .decode(rec.body["data"].as_str().unwrap_or_default())
                            .unwrap_or_default();
                        let mut out = OpOutput::empty(200);
                        out.body = Body::Bytes {
                            content_type: rec.body["contentType"]
                                .as_str()
                                .unwrap_or("application/octet-stream")
                                .into(),
                            data: data.into(),
                        };
                        out.headers.push((
                            "x-goog-hash".into(),
                            format!(
                                "crc32c={},md5={}",
                                rec.body["crc32c"].as_str().unwrap_or_default(),
                                rec.body["md5Hash"].as_str().unwrap_or_default()
                            ),
                        ));
                        return Ok(out);
                    }
                    _ => object_view(&rec.body),
                }
            }
            _ => return Err(CloudError::not_implemented("storage", op)),
        }))
    }
}

fn object_view(body: &Value) -> Value {
    let mut v = body.clone();
    v.as_object_mut().map(|o| o.remove("data"));
    v
}

fn project_number(project: &str) -> String {
    let n = project
        .bytes()
        .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(b)));
    format!("{}", 100_000_000_000 + n % 900_000_000_000)
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[async_trait::async_trait]
impl ServiceFacade for Storage {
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
        self.handle(ctx, meta.name, &input)
    }
}
