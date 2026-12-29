#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use mcle_cloud_ibm::records::{self, Kind, Records};
use mcle_cloud_ibm::xml;
use mcle_engine_object::{Entry, ObjectEngine, Version, Versioning};
use mcle_s3::{Buckets, S3Objects};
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
    objects: S3Objects,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let buckets = Arc::new(CosBuckets {
        records: Records::new(host),
        objects: ObjectEngine::new(host),
        host: host.clone(),
    });
    Arc::new(Cos {
        records: Records::new(host),
        objects: S3Objects::new(host, buckets),
    })
}

/// Bucket names are global, so the object-engine key is the name.
fn bucket_key(bucket: &str) -> String {
    format!("ibm-cos/{bucket}")
}

struct CosBuckets {
    records: Records,
    objects: ObjectEngine,
    host: Host,
}

impl CosBuckets {
    /// Objects kept as `cos.object` records by earlier releases move into the object engine.
    fn adopt_legacy(&self, ctx: &RequestContext, bucket: &str) {
        for o in self.records.children(ctx, &OBJECT, "/bucket", bucket) {
            let key = o["key"].as_str().unwrap_or_default().to_string();
            let modified = o["last_modified"]
                .as_str()
                .and_then(|t| {
                    time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .unwrap_or_else(|| self.host.clock.now());
            let entry = Entry {
                versions: vec![Version {
                    id: o["version_id"].as_str().unwrap_or("null").to_string(),
                    delete_marker: false,
                    etag: format!("\"{}\"", o["etag"].as_str().unwrap_or_default()),
                    data: B64
                        .decode(o["data"].as_str().unwrap_or_default())
                        .unwrap_or_default(),
                    modified,
                    parts: Vec::new(),
                    meta: json!({
                        "ContentType": o["content_type"],
                        "Metadata": {},
                        "Tags": [],
                        "StorageClass": "STANDARD",
                    }),
                }],
            };
            if self
                .objects
                .adopt(&ctx.sandbox, &bucket_key(bucket), &key, &entry)
                .is_ok()
            {
                let _ = self
                    .records
                    .delete(ctx, &OBJECT, &format!("{bucket}/{key}"));
            }
        }
    }
}

impl Buckets for CosBuckets {
    fn key(&self, ctx: &RequestContext, bucket: &str) -> Result<String, CloudError> {
        self.records
            .find(ctx, &BUCKET, bucket)
            .ok_or_else(|| no_bucket(bucket))?;
        self.adopt_legacy(ctx, bucket);
        Ok(bucket_key(bucket))
    }

    fn versioning(&self, ctx: &RequestContext, bucket: &str) -> Versioning {
        match self
            .records
            .find(ctx, &BUCKET, bucket)
            .and_then(|b| b["versioning"].as_str().map(str::to_string))
            .as_deref()
        {
            Some("Enabled") => Versioning::Enabled,
            Some("Suspended") => Versioning::Suspended,
            _ => Versioning::Unversioned,
        }
    }

    fn lifecycle(&self, ctx: &RequestContext, bucket: &str) -> Option<Value> {
        self.records
            .find(ctx, &BUCKET, bucket)
            .and_then(|b| b.get("lifecycle").cloned())
    }
}

/// The S3 operation an IBM COS operation is; `PUT` on a key is a copy with `x-amz-copy-source`.
fn s3_op(op: &str, input: &OpInput) -> Option<&'static str> {
    let copy = input.header("x-amz-copy-source").is_some();
    Some(match op {
        "put_object" if copy => "CopyObject",
        "put_object" => "PutObject",
        "upload_part" if copy => "UploadPartCopy",
        "upload_part" => "UploadPart",
        "get_object" => "GetObject",
        "head_object" => "HeadObject",
        "delete_object" => "DeleteObject",
        "delete_objects" => "DeleteObjects",
        "list_objects" if input.query("list-type") == Some("2") => "ListObjectsV2",
        "list_objects" => "ListObjects",
        "list_object_versions" => "ListObjectVersions",
        "create_multipart_upload" => "CreateMultipartUpload",
        "complete_multipart_upload" => "CompleteMultipartUpload",
        "abort_multipart_upload" => "AbortMultipartUpload",
        "list_parts" => "ListParts",
        "list_multipart_uploads" => "ListMultipartUploads",
        "get_object_tagging" => "GetObjectTagging",
        "put_object_tagging" => "PutObjectTagging",
        "delete_object_tagging" => "DeleteObjectTagging",
        _ => return None,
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

/// `Days`, or `Years` of 365, of a `DefaultRetention` element.
fn retention_days(v: &Value) -> Option<i64> {
    let number = |k: &str| v[k].as_str().and_then(|d| d.parse::<i64>().ok());
    number("Days").or_else(|| number("Years").map(|y| y.saturating_mul(365)))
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

impl Cos {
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
        let mut owned = self.records.children(
            ctx,
            &BUCKET,
            "/_instance",
            guid.as_str().unwrap_or_default(),
        );
        owned.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        // Only the extended listing filters and pages.
        let query = |k: &str| input.query(k).filter(|_| extended).unwrap_or_default();
        let (prefix, marker) = (query("prefix"), query("marker"));
        let max = query("max-keys")
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=1000).contains(n))
            .unwrap_or(1000);
        owned.retain(|b| {
            let name = b["name"].as_str().unwrap_or_default();
            name.starts_with(prefix) && name > marker
        });
        let truncated = extended && owned.len() > max;
        if extended {
            owned.truncate(max);
        }
        let buckets: Vec<Value> = owned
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
            body["IsTruncated"] = json!(truncated.to_string());
            body["Marker"] = json!(marker);
            body["MaxKeys"] = json!(max.to_string());
            body["Prefix"] = json!(prefix);
        }
        xml::output(200, "ListAllMyBucketsResult", &body)
    }

    /// Refuses a write that would remove an object a retention setting still protects: the
    /// bucket's protection policy without versioning, or Object Lock's default retention for
    /// a delete of one version.
    fn retained(
        &self,
        ctx: &RequestContext,
        op: &str,
        name: &str,
        key: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let Some(b) = self.records.find(ctx, &BUCKET, name) else {
            return Ok(());
        };
        let version = input.query("versionId").filter(|v| !v.is_empty());
        let days = if b["versioning"] != "Enabled" {
            retention_days(&b["protection"]["DefaultRetention"])
        } else if op == "DeleteObject" && version.is_some() {
            retention_days(&b["object_lock"]["Rule"]["DefaultRetention"])
        } else {
            None
        };
        let Some(days) = days.filter(|d| *d > 0) else {
            return Ok(());
        };
        let keys: Vec<String> = match op {
            "PutObject" | "CopyObject" | "CompleteMultipartUpload" | "DeleteObject" => {
                vec![key.to_string()]
            }
            "DeleteObjects" => {
                let listed = &input.body["Delete"]["Object"];
                let one = std::slice::from_ref(listed);
                listed
                    .as_array()
                    .map_or(one, Vec::as_slice)
                    .iter()
                    .filter_map(|o| o["Key"].as_str().map(str::to_string))
                    .collect()
            }
            _ => return Ok(()),
        };
        let bucket = self.objects.buckets().key(ctx, name)?;
        let now = self.records.host().clock.now();
        let kept = keys.iter().any(|k| {
            self.objects
                .engine()
                .get(&ctx.sandbox, &bucket, k, version)
                .is_ok_and(|v| {
                    v.modified
                        .checked_add(time::Duration::days(days.min(365_000)))
                        .is_none_or(|until| now < until)
                })
        });
        if kept {
            return Err(s3(
                403,
                "AccessDenied",
                "Access Denied because the object is protected by a retention policy.",
            ));
        }
        Ok(())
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
        if let Some(op) = s3_op(op, input) {
            self.retained(ctx, op, &name, &key, input)?;
            return self.objects.serve(ctx, op, &name, &key, input);
        }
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
            "delete_bucket" => {
                let engine = self.objects.engine();
                let b = self.objects.buckets().key(ctx, &name)?;
                if !engine.is_empty(&ctx.sandbox, &b) {
                    return Err(s3(
                        409,
                        "BucketNotEmpty",
                        "The bucket you tried to delete is not empty.",
                    ));
                }
                self.records.delete(ctx, &BUCKET, &name)?;
                engine.purge(&ctx.sandbox, &b);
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
