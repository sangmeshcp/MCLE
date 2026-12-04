#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use mcle_cloud_ibm::records::{self, Kind, Records};
use mcle_cloud_ibm::xml;
use mcle_sdk::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub static BUCKET: Kind = Kind::new("cos.bucket", "Bucket");
static OBJECT: Kind = Kind::new("cos.object", "Object");

const STORAGE_CLASSES: [&str; 5] = ["standard", "vault", "cold", "smart", "onerate_active"];

pub struct Cos {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Cos {
        records: Records::new(host),
    })
}

fn s3(status: u16, code: &str, msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_status(status).with_code(code)
}

fn no_bucket(name: &str) -> CloudError {
    s3(
        404,
        "NoSuchBucket",
        format!("The specified bucket does not exist: {name}"),
    )
}

/// The bucket name must be 3-63 lowercase letters, digits, `-` or `.`.
fn valid_name(n: &str) -> bool {
    (3..=63).contains(&n.len())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        && n.starts_with(|c: char| c.is_ascii_alphanumeric())
        && n.ends_with(|c: char| c.is_ascii_alphanumeric())
}

/// The location label of an S3 host (`s3.private.us-south.cloud-object-storage…`).
fn host_location(input: &OpInput) -> String {
    input
        .header("host")
        .unwrap_or_default()
        .split('.')
        .skip(1)
        .find(|l| !matches!(*l, "private" | "direct"))
        .filter(|l| !l.starts_with("cloud-object-storage"))
        .unwrap_or("us")
        .to_string()
}

fn no_key(key: &str) -> CloudError {
    s3(
        404,
        "NoSuchKey",
        format!("The specified key does not exist: {key}"),
    )
}

/// RFC 7231 date for `Last-Modified` from a stored RFC 3339 timestamp.
fn http_date(ts: &str) -> String {
    use time::format_description::well_known::{Rfc2822, Rfc3339};
    time::OffsetDateTime::parse(ts, &Rfc3339)
        .ok()
        .and_then(|t| t.format(&Rfc2822).ok())
        .map(|d| d.replace("+0000", "GMT"))
        .unwrap_or_default()
}

fn object_headers(mut out: OpOutput, o: &Value) -> OpOutput {
    out = out
        .with_header(
            "etag",
            format!("\"{}\"", o["etag"].as_str().unwrap_or_default()),
        )
        .with_header(
            "last-modified",
            http_date(o["last_modified"].as_str().unwrap_or_default()),
        );
    if let Some(v) = o["version_id"].as_str().filter(|v| *v != "null") {
        out = out.with_header("x-amz-version-id", v);
    }
    out
}

impl Cos {
    fn object(&self, ctx: &RequestContext, bucket: &str, key: &str) -> Result<Value, CloudError> {
        self.bucket(ctx, bucket)?;
        self.records
            .find(ctx, &OBJECT, &format!("{bucket}/{key}"))
            .ok_or_else(|| no_key(key))
    }

    fn objects(&self, ctx: &RequestContext, bucket: &str, prefix: &str) -> Vec<Value> {
        let mut os: Vec<Value> = self
            .records
            .children(ctx, &OBJECT, "/bucket", bucket)
            .into_iter()
            .filter(|o| o["key"].as_str().is_some_and(|k| k.starts_with(prefix)))
            .collect();
        os.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
        os
    }

    fn put_object(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        bucket: &str,
        key: &str,
    ) -> Result<OpOutput, CloudError> {
        let b = self.bucket(ctx, bucket)?;
        let data = &input.raw;
        let etag: String = mcle_cloud_ibm::hash::md5(data)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect();
        let version = if b["versioning"] == "Enabled" {
            self.records.uuid()
        } else {
            "null".to_string()
        };
        let o = json!({
            "key": key, "bucket": bucket, "size": data.len(), "etag": etag, "version_id": version,
            "content_type": input.header("content-type").unwrap_or("binary/octet-stream"),
            "last_modified": self.records.now(), "data": B64.encode(data),
        });
        self.records
            .put(ctx, &OBJECT, &format!("{bucket}/{key}"), &o)?;
        Ok(object_headers(OpOutput::empty(200), &o))
    }

    fn bucket(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.records
            .find(ctx, &BUCKET, name)
            .ok_or_else(|| no_bucket(name))
    }

    fn create_bucket(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        name: &str,
    ) -> Result<OpOutput, CloudError> {
        if !valid_name(name) {
            return Err(s3(
                400,
                "InvalidBucketName",
                "The specified bucket is not valid.",
            ));
        }
        let instance = input.header("ibm-service-instance-id").ok_or_else(|| {
            s3(
                400,
                "InvalidArgument",
                "ibm-service-instance-id is required",
            )
        })?;
        let ri = self
            .records
            .instance(ctx, "cloud-object-storage", instance)
            .ok_or_else(|| {
                s3(
                    403,
                    "AccessDenied",
                    format!("Service instance {instance} does not exist"),
                )
            })?;
        let constraint = input
            .body
            .pointer("/CreateBucketConfiguration/LocationConstraint")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .map_or_else(
                || format!("{}-standard", host_location(input)),
                str::to_string,
            );
        let (location, class) = constraint.rsplit_once('-').unwrap_or_default();
        if location.is_empty() || !STORAGE_CLASSES.contains(&class) {
            return Err(s3(
                400,
                "InvalidLocationConstraint",
                "The specified location-constraint is not valid",
            ));
        }
        if let Some(b) = self.records.find(ctx, &BUCKET, name) {
            let code = if b["_instance"] == ri["guid"] {
                "BucketAlreadyOwnedByYou"
            } else {
                "BucketAlreadyExists"
            };
            return Err(s3(409, code, "The requested bucket name is not available."));
        }
        let instance_crn = ri["crn"].as_str().unwrap_or_default();
        let mut b = json!({
            "name": name,
            "crn": format!("{}:bucket:{name}", instance_crn.trim_end_matches(':')),
            "created": self.records.now(),
            "location_constraint": constraint,
            "_instance": ri["guid"],
            "_instance_crn": instance_crn,
        });
        if input.header("x-amz-bucket-object-lock-enabled") == Some("true") {
            b["object_lock"] = json!({"ObjectLockEnabled": "Enabled"});
            b["versioning"] = json!("Enabled");
        }
        if let Some(k) = input.header("ibm-sse-kp-customer-root-key-crn") {
            b["kp_key"] = json!(k);
        }
        self.records.create(ctx, &BUCKET, name, b)?;
        Ok(OpOutput::empty(200).with_header("location", format!("/{name}")))
    }

    fn list(&self, ctx: &RequestContext, input: &OpInput, extended: bool) -> OpOutput {
        let instance = input.header("ibm-service-instance-id").unwrap_or_default();
        let guid = self
            .records
            .instance(ctx, "cloud-object-storage", instance)
            .map(|i| i["guid"].clone())
            .unwrap_or_default();
        let buckets: Vec<Value> = self
            .records
            .children(
                ctx,
                &BUCKET,
                "/_instance",
                guid.as_str().unwrap_or_default(),
            )
            .iter()
            .map(|b| {
                let mut v = json!({"Name": b["name"], "CreationDate": b["created"]});
                if extended {
                    v["LocationConstraint"] = b["location_constraint"].clone();
                }
                v
            })
            .collect();
        let mut body = json!({
            "Owner": {"ID": guid, "DisplayName": guid},
            "Buckets": {"Bucket": buckets},
        });
        if extended {
            body["IsTruncated"] = json!("false");
            body["Marker"] = json!("");
        }
        xml::output(200, "ListAllMyBucketsResult", &body)
    }

    fn set(
        &self,
        ctx: &RequestContext,
        name: &str,
        field: &str,
        v: Value,
    ) -> Result<OpOutput, CloudError> {
        self.bucket(ctx, name)?;
        self.records.modify(ctx, &BUCKET, name, |b| {
            b[field] = v;
            Ok(())
        })?;
        Ok(OpOutput::empty(200))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let name = input.param("bucket").unwrap_or_default().to_string();
        let key = input.param("key").unwrap_or_default().to_string();
        let body = &input.body;
        match op {
            "list_buckets" => Ok(self.list(ctx, input, false)),
            "list_buckets_extended" => Ok(self.list(ctx, input, true)),
            "create_bucket" => self.create_bucket(ctx, input, &name),
            "head_bucket" => {
                let b = self.bucket(ctx, &name)?;
                let mut out = OpOutput::empty(200)
                    .with_header("ibm-sse-kp-enabled", b.get("kp_key").is_some().to_string());
                if let Some(k) = b["kp_key"].as_str() {
                    out = out.with_header("ibm-sse-kp-customer-root-key-crn", k);
                }
                Ok(out)
            }
            "list_objects" => {
                self.bucket(ctx, &name)?;
                let prefix = input.query("prefix").unwrap_or_default();
                let contents: Vec<Value> = self
                    .objects(ctx, &name, prefix)
                    .iter()
                    .map(|o| {
                        json!({"Key": o["key"], "LastModified": o["last_modified"],
                        "ETag": format!("\"{}\"", o["etag"].as_str().unwrap_or_default()),
                        "Size": o["size"], "StorageClass": "STANDARD"})
                    })
                    .collect();
                Ok(xml::output(
                    200,
                    "ListBucketResult",
                    &json!({"Name": name, "Prefix": prefix, "Marker": "", "MaxKeys": 1000,
                        "IsTruncated": "false", "Contents": contents}),
                ))
            }
            "list_object_versions" => {
                self.bucket(ctx, &name)?;
                let prefix = input.query("prefix").unwrap_or_default();
                let versions: Vec<Value> = self
                    .objects(ctx, &name, prefix)
                    .iter()
                    .map(|o| {
                        json!({"Key": o["key"], "VersionId": o["version_id"], "IsLatest": "true",
                        "LastModified": o["last_modified"], "Size": o["size"],
                        "ETag": format!("\"{}\"", o["etag"].as_str().unwrap_or_default())})
                    })
                    .collect();
                Ok(xml::output(
                    200,
                    "ListVersionsResult",
                    &json!({"Name": name, "Prefix": prefix, "KeyMarker": "", "VersionIdMarker": "",
                        "MaxKeys": 1000, "IsTruncated": "false", "Version": versions}),
                ))
            }
            "put_object" => self.put_object(ctx, input, &name, &key),
            "head_object" => {
                let o = self.object(ctx, &name, &key)?;
                let out = OpOutput::empty(200)
                    .with_header(
                        "content-type",
                        o["content_type"].as_str().unwrap_or_default(),
                    )
                    .with_header("content-length", o["size"].to_string());
                Ok(object_headers(out, &o))
            }
            "get_object" => {
                let o = self.object(ctx, &name, &key)?;
                let data = B64
                    .decode(o["data"].as_str().unwrap_or_default())
                    .unwrap_or_default();
                let out = OpOutput {
                    status: 200,
                    headers: Vec::new(),
                    body: Body::Bytes {
                        content_type: o["content_type"].as_str().unwrap_or_default().to_string(),
                        data: Bytes::from(data),
                    },
                };
                Ok(object_headers(out, &o))
            }
            "delete_object" => {
                self.bucket(ctx, &name)?;
                let id = format!("{name}/{key}");
                let matches = self.records.find(ctx, &OBJECT, &id).is_some_and(|o| {
                    input
                        .query("versionId")
                        .is_none_or(|v| o["version_id"] == v)
                });
                if matches {
                    self.records.delete(ctx, &OBJECT, &id)?;
                }
                Ok(OpOutput::empty(204))
            }
            "delete_bucket" => {
                self.bucket(ctx, &name)?;
                if !self.objects(ctx, &name, "").is_empty() {
                    return Err(s3(
                        409,
                        "BucketNotEmpty",
                        "The bucket you tried to delete is not empty.",
                    ));
                }
                self.records.delete(ctx, &BUCKET, &name)?;
                Ok(OpOutput::empty(204))
            }
            "get_bucket_versioning" => {
                let b = self.bucket(ctx, &name)?;
                let v = match b["versioning"].as_str() {
                    Some(s) => json!({"Status": s}),
                    None => json!({}),
                };
                Ok(xml::output(200, "VersioningConfiguration", &v))
            }
            "put_bucket_versioning" => {
                let status = body
                    .pointer("/VersioningConfiguration/Status")
                    .and_then(Value::as_str)
                    .filter(|s| matches!(*s, "Enabled" | "Suspended"))
                    .ok_or_else(|| {
                        s3(400, "MalformedXML", "Status must be Enabled or Suspended")
                    })?;
                let b = self.bucket(ctx, &name)?;
                if status == "Suspended" && b.get("object_lock").is_some() {
                    return Err(s3(
                        409,
                        "InvalidBucketState",
                        "Versioning cannot be suspended on a bucket with Object Lock",
                    ));
                }
                self.set(ctx, &name, "versioning", json!(status))
            }
            "get_bucket_lifecycle_configuration" => {
                let b = self.bucket(ctx, &name)?;
                match b.get("lifecycle") {
                    Some(l) => Ok(xml::output(200, "LifecycleConfiguration", l)),
                    None => Err(s3(
                        404,
                        "NoSuchLifecycleConfiguration",
                        "The lifecycle configuration does not exist",
                    )),
                }
            }
            "put_bucket_lifecycle_configuration" => {
                let l = body
                    .get("LifecycleConfiguration")
                    .filter(|l| l.get("Rule").is_some())
                    .cloned()
                    .ok_or_else(|| {
                        s3(
                            400,
                            "MalformedXML",
                            "LifecycleConfiguration.Rule is required",
                        )
                    })?;
                self.set(ctx, &name, "lifecycle", l)
            }
            "delete_bucket_lifecycle" => {
                self.bucket(ctx, &name)?;
                self.records.modify(ctx, &BUCKET, &name, |b| {
                    if let Some(m) = b.as_object_mut() {
                        m.remove("lifecycle");
                    }
                    Ok(())
                })?;
                Ok(OpOutput::empty(204))
            }
            "get_bucket_protection_configuration" => {
                let b = self.bucket(ctx, &name)?;
                let p = b.get("protection").cloned().unwrap_or_else(|| json!({}));
                Ok(xml::output(200, "ProtectionConfiguration", &p))
            }
            "put_bucket_protection_configuration" => {
                let mut p = body
                    .get("ProtectionConfiguration")
                    .cloned()
                    .ok_or_else(|| {
                        s3(400, "MalformedXML", "ProtectionConfiguration is required")
                    })?;
                let days = |k: &str| {
                    p.pointer(&format!("/{k}/Days"))
                        .and_then(Value::as_str)
                        .and_then(|d| d.parse::<i64>().ok())
                        .unwrap_or(0)
                };
                let (min, def, max) = (
                    days("MinimumRetention"),
                    days("DefaultRetention"),
                    days("MaximumRetention"),
                );
                if !(min <= def && def <= max) {
                    return Err(s3(
                        400,
                        "InvalidArgument",
                        "Retention periods must satisfy minimum <= default <= maximum",
                    ));
                }
                p["Status"] = json!("COMPLIANCE");
                self.set(ctx, &name, "protection", p)
            }
            "get_object_lock_configuration" => {
                let b = self.bucket(ctx, &name)?;
                match b.get("object_lock") {
                    Some(o) => Ok(xml::output(200, "ObjectLockConfiguration", o)),
                    None => Err(s3(
                        404,
                        "ObjectLockConfigurationNotFoundError",
                        "Object Lock configuration does not exist for this bucket",
                    )),
                }
            }
            "put_object_lock_configuration" => {
                let o = body
                    .get("ObjectLockConfiguration")
                    .cloned()
                    .ok_or_else(|| {
                        s3(400, "MalformedXML", "ObjectLockConfiguration is required")
                    })?;
                if self.bucket(ctx, &name)?["versioning"] != "Enabled" {
                    return Err(s3(
                        409,
                        "InvalidBucketState",
                        "Versioning must be enabled to configure Object Lock",
                    ));
                }
                self.set(ctx, &name, "object_lock", o)
            }
            _ => Err(CloudError::not_implemented("cos", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Cos {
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
        self.handle(ctx, &input, meta.name)
    }
}
