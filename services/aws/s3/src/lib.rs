#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod acl;
mod configs;
mod metadata;
mod notify;
mod object_extras;
mod select;
mod through;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_engine_object::{Entry, ObjectEngine, Version, Versioning, NULL_VERSION};
use mcle_engine_queue::QueueEngine;
use mcle_s3::{err, Buckets, Change, Encryption, S3Objects};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use notify::{Bucket, Notifier};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const OWNER: &str = "75aa57f09aa0c8caeab4f8c24e99d10f8e7faeebf76c078efc7c6caea54ba06a";

/// Buckets and their sub-resources are generic CRUD; objects are the object engine's.
pub struct S3 {
    generic: GenericCrudFacade,
    objects: S3Objects,
    buckets: Arc<S3Buckets>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let buckets = Arc::new(S3Buckets {
        crud: CrudEngine::new(host),
        objects: ObjectEngine::new(host),
        legacy: Store::new(host.state.clone(), "aws-s3-objects"),
        host: host.clone(),
        points: mcle_s3::points::Points::new(host),
        notifier: Notifier {
            host: host.clone(),
            queues: QueueEngine::new(host),
        },
    });
    Arc::new(S3 {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        objects: S3Objects::new(host, buckets.clone()),
        buckets,
    })
}

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// Object-engine keys are `{account}/{bucket}`; bucket records are `{account}/{region}/{bucket}`.
fn bucket_key(ctx: &RequestContext, bucket: &str) -> String {
    format!("{}/{bucket}", scope(ctx).0)
}

fn record_id(ctx: &RequestContext, bucket: &str) -> String {
    let (account, region) = scope(ctx);
    format!("{account}/{region}/{bucket}")
}

fn no_such_bucket() -> CloudError {
    err(
        ErrorKind::NotFound,
        "NoSuchBucket",
        "The specified bucket does not exist",
    )
}

struct S3Buckets {
    crud: CrudEngine,
    objects: ObjectEngine,
    /// Objects as stored before the object engine; moved into it on first use of a bucket.
    legacy: Store<Value>,
    host: Host,
    notifier: Notifier,
    points: mcle_s3::points::Points,
}

impl S3Buckets {
    fn field(&self, ctx: &RequestContext, bucket: &str, name: &str) -> Option<Value> {
        let rec = self
            .crud
            .get(&ctx.sandbox, "bucket", &record_id(ctx, bucket))?;
        Some(rec.body.get(name)?.clone()).filter(|v| !v.is_null())
    }

    fn test_event(&self, ctx: &RequestContext, bucket: &str) {
        if let Some(config) = self.field(ctx, bucket, "NotificationConfiguration") {
            let (account, region) = scope(ctx);
            let b = Bucket {
                name: bucket,
                account: &account,
                region: &region,
            };
            self.notifier.test_event(ctx, &b, &config);
        }
    }

    fn adopt_legacy(&self, ctx: &RequestContext, bucket: &str) {
        let key = bucket_key(ctx, bucket);
        let owner = format!("{key}/");
        for (k, o) in self.legacy.list(&ctx.sandbox, &owner) {
            let name = k[owner.len()..].to_string();
            let data = B64
                .decode(o["Data"].as_str().unwrap_or_default())
                .unwrap_or_default();
            let modified = o["LastModified"]
                .as_str()
                .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
                .unwrap_or_else(|| self.host.clock.now());
            let mut meta = o.clone();
            if let Some(m) = meta.as_object_mut() {
                for f in [
                    "Key",
                    "ETag",
                    "Size",
                    "Data",
                    "LastModified",
                    "LastModifiedHttp",
                ] {
                    m.remove(f);
                }
            }
            let entry = Entry {
                versions: vec![Version {
                    id: NULL_VERSION.into(),
                    delete_marker: false,
                    etag: o["ETag"].as_str().unwrap_or_default().to_string(),
                    data,
                    modified,
                    parts: Vec::new(),
                    meta,
                }],
            };
            if self
                .objects
                .adopt(&ctx.sandbox, &key, &name, &entry)
                .is_ok()
            {
                self.legacy.delete(&ctx.sandbox, &k);
            }
        }
    }
}

impl Buckets for S3Buckets {
    fn key(&self, ctx: &RequestContext, bucket: &str) -> Result<String, CloudError> {
        self.crud
            .get(&ctx.sandbox, "bucket", &record_id(ctx, bucket))
            .ok_or_else(no_such_bucket)?;
        self.adopt_legacy(ctx, bucket);
        Ok(bucket_key(ctx, bucket))
    }

    fn versioning(&self, ctx: &RequestContext, bucket: &str) -> Versioning {
        let rec = self
            .crud
            .get(&ctx.sandbox, "bucket", &record_id(ctx, bucket));
        let conf = rec.map(|r| r.body["VersioningConfiguration"].clone());
        let status = conf
            .as_ref()
            .and_then(|c| {
                c.get("Status")
                    .or_else(|| c.pointer("/VersioningConfiguration/Status"))
            })
            .and_then(Value::as_str);
        match status {
            Some("Enabled") => Versioning::Enabled,
            Some("Suspended") => Versioning::Suspended,
            _ => Versioning::Unversioned,
        }
    }

    fn lifecycle(&self, ctx: &RequestContext, bucket: &str) -> Option<Value> {
        self.field(ctx, bucket, "LifecycleConfiguration")
    }

    /// New objects are encrypted with `AES256` unless the bucket says otherwise.
    fn encryption(&self, ctx: &RequestContext, bucket: &str) -> Option<Encryption> {
        let config = self
            .field(ctx, bucket, "ServerSideEncryptionConfiguration")
            .unwrap_or_default();
        let config = config
            .get("ServerSideEncryptionConfiguration")
            .unwrap_or(&config);
        let rule = match &config["Rule"] {
            Value::Array(rules) => rules.first().cloned().unwrap_or_default(),
            rule => rule.clone(),
        };
        let by_default = &rule["ApplyServerSideEncryptionByDefault"];
        Some(Encryption {
            algorithm: by_default["SSEAlgorithm"]
                .as_str()
                .unwrap_or("AES256")
                .to_string(),
            key: by_default["KMSMasterKeyID"].as_str().map(str::to_string),
            bucket_key: rule["BucketKeyEnabled"] == true || rule["BucketKeyEnabled"] == "true",
        })
    }

    fn new_object(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        input: &OpInput,
        meta: &mut Value,
    ) -> Result<(), CloudError> {
        self.apply_to_new(ctx, bucket, input, meta)
    }

    fn enforces_archive(&self) -> bool {
        true
    }

    fn changed(&self, ctx: &RequestContext, bucket: &str, changes: Vec<Change>) {
        let Some(config) = self.field(ctx, bucket, "NotificationConfiguration") else {
            return;
        };
        let (account, region) = scope(ctx);
        let b = Bucket {
            name: bucket,
            account: &account,
            region: &region,
        };
        self.notifier.notify(ctx, &b, &config, &changes);
    }
}

/// `PUT /{Bucket}/{Key+}` is PutObject, CopyObject, UploadPart or UploadPartCopy depending on
/// the query and the copy-source header, whichever route matched.
fn object_op<'a>(name: &'a str, input: &OpInput) -> &'a str {
    if !matches!(
        name,
        "PutObject" | "CopyObject" | "UploadPart" | "UploadPartCopy"
    ) {
        return name;
    }
    let copy = input.header("x-amz-copy-source").is_some();
    match (input.query("uploadId").is_some(), copy) {
        (true, true) => "UploadPartCopy",
        (true, false) => "UploadPart",
        (false, true) => "CopyObject",
        (false, false) => "PutObject",
    }
}

fn valid_bucket_name(name: &str) -> bool {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    (1..=63).contains(&name.len())
        && name.starts_with(edge)
        && name.ends_with(edge)
        && name.chars().all(|c| edge(c) || c == '.' || c == '-')
        && !name.contains("..")
}

impl S3 {
    /// Validates the name and keeps the requested location so `GetBucketLocation` can echo it.
    fn create_bucket(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let bucket = input.param("Bucket").unwrap_or_default().to_string();
        if !valid_bucket_name(&bucket) {
            return Err(err(
                ErrorKind::InvalidArgument,
                "InvalidBucketName",
                "The specified bucket is not valid.",
            )
            .with_status(400));
        }
        let config = input.body.get("CreateBucketConfiguration");
        let requested = config
            .and_then(|c| c.get("LocationConstraint"))
            .or_else(|| input.body.get("LocationConstraint"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let object_lock = input
            .header("x-amz-bucket-object-lock-enabled")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let id = record_id(ctx, &bucket);
        let out = self.generic.serve_now(ctx, meta, input)?;
        let location = requested.or_else(|| Some(scope(ctx).1).filter(|r| r != "us-east-1"));
        if location.is_some() || object_lock {
            let engine = self.generic.engine();
            if let Some(rec) = engine.get(&ctx.sandbox, "bucket", &id) {
                let mut body = rec.body.clone();
                if let Some(location) = location {
                    body["LocationConstraint"] = json!(location);
                }
                if object_lock {
                    body["VersioningConfiguration"] = json!({"Status": "Enabled"});
                    body["ObjectLockConfiguration"] = json!({"ObjectLockEnabled": "Enabled"});
                }
                engine.replace(&ctx.sandbox, rec, body)?;
            }
        }
        Ok(out)
    }

    /// The caller's buckets of the request's region by name, optionally by prefix and in pages.
    fn list_buckets(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let (account, region) = scope(ctx);
        // ListDirectoryBuckets is the same request signed for the s3express service.
        let directory = input
            .header("authorization")
            .is_some_and(|a| a.contains("/s3express/aws4_request"));
        let prefix = input.query("prefix").unwrap_or_default();
        let max = match input
            .query("max-buckets")
            .or_else(|| input.query("max-directory-buckets"))
        {
            None => usize::MAX,
            Some(n) => n
                .parse()
                .ok()
                .filter(|n| (1..=10000).contains(n))
                .ok_or_else(|| {
                    err(
                        ErrorKind::InvalidArgument,
                        "InvalidArgument",
                        "Argument max-buckets must be an integer between 1 and 10000",
                    )
                    .with_status(400)
                })?,
        };
        let after = match input.query("continuation-token") {
            None => String::new(),
            Some(t) => B64
                .decode(t)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or_else(|| {
                    err(
                        ErrorKind::InvalidArgument,
                        "InvalidArgument",
                        "The continuation token provided is incorrect",
                    )
                    .with_status(400)
                })?,
        };
        let parent = format!("{account}/{region}");
        let mut buckets = self.generic.engine().list(&ctx.sandbox, "bucket", &parent);
        buckets.retain(|b| {
            b.parent == parent
                && b.name.ends_with("--x-s3") == directory
                && b.name.starts_with(prefix)
                && b.name > after
                && input.query("bucket-region").is_none_or(|r| r == region)
        });
        buckets.sort_by(|a, b| a.name.cmp(&b.name));
        let more = buckets.len() > max;
        buckets.truncate(max);
        let mut x = String::from("<Buckets>");
        for b in &buckets {
            x.push_str(&format!(
                "<Bucket><Name>{name}</Name><CreationDate>{}</CreationDate><BucketRegion>{}</BucketRegion><BucketArn>arn:aws:s3:::{name}</BucketArn></Bucket>",
                b.created.format(&Rfc3339).unwrap_or_default(),
                mcle_s3::escape(&region),
                name = mcle_s3::escape(&b.name),
            ));
        }
        x.push_str("</Buckets>");
        if let (true, Some(last)) = (more, buckets.last()) {
            x.push_str(&format!(
                "<ContinuationToken>{}</ContinuationToken>",
                B64.encode(&last.name)
            ));
        }
        if !prefix.is_empty() {
            x.push_str(&format!("<Prefix>{}</Prefix>", mcle_s3::escape(prefix)));
        }
        Ok(OpOutput {
            status: 200,
            headers: vec![],
            body: Body::Text {
                content_type: "application/xml".into(),
                data: format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListAllMyBucketsResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Owner><ID>{OWNER}</ID><DisplayName>mcle</DisplayName></Owner>{x}</ListAllMyBucketsResult>"),
            },
        })
    }

    /// Lifecycle rules go through the generic facade; the transition size default is a header,
    /// kept on the bucket and echoed on every lifecycle response.
    fn lifecycle(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        const HEADER: &str = "x-amz-transition-default-minimum-object-size";
        let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
        let requested = input.header(HEADER).map(str::to_string);
        let out = self.generic.serve_now(ctx, meta, input)?;
        let engine = self.generic.engine();
        let rec = engine.get(&ctx.sandbox, "bucket", &id);
        let size = match (requested, rec) {
            (Some(v), Some(rec)) if meta.name.starts_with("Put") => {
                let mut body = rec.body.clone();
                body["TransitionDefaultMinimumObjectSize"] = json!(v);
                engine.replace(&ctx.sandbox, rec, body)?;
                v
            }
            (_, rec) => rec
                .and_then(|r| {
                    r.body["TransitionDefaultMinimumObjectSize"]
                        .as_str()
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "all_storage_classes_128K".into()),
        };
        Ok(out.with_header(HEADER, size))
    }
}

impl S3 {
    /// Answers the operations on buckets; an operation on objects gets its input back.
    fn bucket_op(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        input: OpInput,
    ) -> Result<Result<OpOutput, OpInput>, CloudError> {
        // The bucket's record holds its configuration and tags, which arrive one at a time.
        let _record = input.param("Key").is_none().then(|| {
            let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
            self.generic.engine().lock(&ctx.sandbox, "bucket", &id)
        });
        if meta.name == "GetBucketLocation" {
            let bucket = input.param("Bucket").unwrap_or_default();
            let rec = self
                .generic
                .engine()
                .get(&ctx.sandbox, "bucket", &record_id(ctx, bucket))
                .ok_or_else(no_such_bucket)?;
            let location =
                mcle_s3::escape(rec.body["LocationConstraint"].as_str().unwrap_or_default());
            return Ok(Ok(OpOutput {
                status: 200,
                headers: vec![],
                body: Body::Text {
                    content_type: "application/xml".into(),
                    data: format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<LocationConstraint xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{location}</LocationConstraint>"
                    ),
                },
            }));
        }
        if meta.name == "CreateBucket" {
            return self.create_bucket(ctx, meta, input).map(Ok);
        }
        if meta.name == "ListBuckets" {
            return self.list_buckets(ctx, &input).map(Ok);
        }
        if meta.name == "GetBucketPolicyStatus" {
            let bucket = input.param("Bucket").unwrap_or_default();
            let rec = self
                .generic
                .engine()
                .get(&ctx.sandbox, "bucket", &record_id(ctx, bucket))
                .ok_or_else(no_such_bucket)?;
            let policy = rec.body["Policy"].as_str().ok_or_else(|| {
                err(
                    ErrorKind::NotFound,
                    "NoSuchBucketPolicy",
                    "The bucket policy does not exist",
                )
                .with_status(404)
            })?;
            return Ok(Ok(mcle_s3::xml_output(
                200,
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<PolicyStatus xmlns=\"{}\"><IsPublic>{}</IsPublic></PolicyStatus>",
                    mcle_s3::NS,
                    mcle_s3::points::is_public(policy)
                ),
            )));
        }
        if meta.name == "PutBucketVersioning" {
            let bucket = input.param("Bucket").unwrap_or_default();
            let config = input
                .body
                .get("VersioningConfiguration")
                .unwrap_or(&input.body);
            if config["Status"] != "Enabled" && self.buckets.object_lock(ctx, bucket).is_some() {
                return Err(err(
                    ErrorKind::Conflict,
                    "InvalidBucketState",
                    "An Object Lock configuration is present on this bucket, so the versioning state cannot be changed.",
                )
                .with_status(409));
            }
        }
        if meta.name == "HeadBucket" {
            let region = scope(ctx).1;
            let out = self.generic.serve_now(ctx, meta, input)?;
            return Ok(Ok(out.with_header("x-amz-bucket-region", region)));
        }
        if meta.name == "DeleteBucket" {
            let bucket = input.param("Bucket").unwrap_or_default().to_string();
            let engine = self.objects.engine();
            let key = match self.objects.buckets().key(ctx, &bucket) {
                Ok(k) => k,
                Err(_) => return self.generic.serve_now(ctx, meta, input).map(Ok),
            };
            if !engine.is_empty(&ctx.sandbox, &key) {
                return Err(err(
                    ErrorKind::Conflict,
                    "BucketNotEmpty",
                    "The bucket you tried to delete is not empty",
                )
                .with_status(409));
            }
            let (account, region) = scope(ctx);
            let points = self
                .buckets
                .points
                .access
                .list(&ctx.sandbox, &format!("{account}/{region}/"));
            if points.iter().any(|(_, p)| p["Bucket"] == bucket.as_str()) {
                return Err(err(
                    ErrorKind::Conflict,
                    "InvalidRequest",
                    "The bucket has access points attached; delete them first",
                )
                .with_status(409));
            }
            let out = self.generic.serve_now(ctx, meta, input)?;
            engine.purge(&ctx.sandbox, &key);
            return Ok(Ok(out));
        }
        if matches!(
            meta.name,
            "PutBucketLifecycleConfiguration" | "GetBucketLifecycleConfiguration"
        ) {
            return self.lifecycle(ctx, meta, input).map(Ok);
        }
        if configs::handles(meta.name) {
            let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
            let engine = self.generic.engine();
            let rec = engine
                .get(&ctx.sandbox, "bucket", &id)
                .ok_or_else(no_such_bucket)?;
            let (body, out) = configs::handle(
                meta.name,
                input.query("id").unwrap_or_default(),
                &input.raw,
                &rec.body,
            )?;
            if let Some(body) = body {
                engine.replace(&ctx.sandbox, rec, body)?;
            }
            return Ok(Ok(out));
        }
        if metadata::handles(meta.name) {
            let bucket = input.param("Bucket").unwrap_or_default().to_string();
            let engine = self.generic.engine();
            let rec = engine
                .get(&ctx.sandbox, "bucket", &record_id(ctx, &bucket))
                .ok_or_else(no_such_bucket)?;
            let (account, region) = scope(ctx);
            let (body, out) =
                metadata::handle(meta.name, &input, &rec.body, (&account, &region, &bucket))?;
            if let Some(body) = body {
                engine.replace(&ctx.sandbox, rec, body)?;
            }
            return Ok(Ok(out));
        }
        if matches!(meta.name, "PutBucketTagging" | "DeleteBucketTagging") {
            let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
            let rec = self.generic.engine().get(&ctx.sandbox, "bucket", &id);
            if rec.is_some_and(|r| r.body["AbacStatus"] == "Enabled") {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "InvalidRequest",
                    "With ABAC enabled, bucket tags are changed with TagResource and UntagResource",
                )
                .with_status(400));
            }
        }
        if meta.name == "PutBucketAcl" {
            let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
            let body = input.body.get("AccessControlPolicy").cloned();
            let policy = acl::policy(&input, body.as_ref().or(Some(&input.body)));
            let out = self.generic.serve_now(ctx, meta, input)?;
            let engine = self.generic.engine();
            if let Some(rec) = engine.get(&ctx.sandbox, "bucket", &id) {
                let mut b = rec.body.clone();
                b["AccessControlPolicy"] = policy;
                engine.replace(&ctx.sandbox, rec, b)?;
            }
            return Ok(Ok(out));
        }
        if meta.name == "PutBucketNotificationConfiguration" {
            let bucket = input.param("Bucket").unwrap_or_default().to_string();
            let out = self.generic.serve_now(ctx, meta, input)?;
            self.buckets.test_event(ctx, &bucket);
            return Ok(Ok(out));
        }
        if meta.name == "PutBucketLogging" {
            let status = input.body.get("BucketLoggingStatus").unwrap_or(&input.body);
            let target = status["LoggingEnabled"]["TargetBucket"].as_str();
            if let Some(target) = target {
                if self.objects.buckets().key(ctx, target).is_err() {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "InvalidTargetBucketForLogging",
                        "The target bucket for logging does not exist",
                    )
                    .with_status(400));
                }
            } else if !status["LoggingEnabled"].is_null() {
                return Err(err(
                    ErrorKind::InvalidArgument,
                    "MalformedXML",
                    "The XML you provided was not well-formed or did not validate against our published schema",
                )
                .with_status(400));
            }
        }
        if matches!(
            meta.name,
            "PutBucketReplication" | "PutObjectLockConfiguration"
        ) {
            let bucket = input.param("Bucket").unwrap_or_default();
            if self.objects.buckets().key(ctx, bucket).is_ok()
                && !matches!(self.buckets.versioning(ctx, bucket), Versioning::Enabled)
            {
                return Err(match meta.name {
                    "PutBucketReplication" => err(
                        ErrorKind::InvalidArgument,
                        "InvalidRequest",
                        "Versioning must be 'Enabled' on the bucket to apply a replication configuration",
                    )
                    .with_status(400),
                    _ => err(
                        ErrorKind::Conflict,
                        "InvalidBucketState",
                        "Versioning must be 'Enabled' on the bucket to apply a Object Lock configuration",
                    )
                    .with_status(409),
                });
            }
        }
        if meta.crud.is_some() {
            return self.generic.serve_now(ctx, meta, input).map(Ok);
        }
        Ok(Err(input))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for S3 {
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
        let (ctx, mut input) = self.through_access_point(ctx, meta.name, input)?;
        let ctx = &ctx;
        // Reaching the facade is the answer: the gateway has judged the permission.
        if meta.name.starts_with("Check") {
            return Ok(OpOutput::empty(200));
        }
        self.check_lock_permissions(ctx, meta.name, &mut input)
            .await?;
        if object_extras::handles(meta.name) {
            return object_extras::serve(ctx, &self.buckets, &self.objects, meta.name, &input);
        }
        let input = match self.bucket_op(ctx, meta, input)? {
            Ok(out) => return Ok(out),
            Err(input) => input,
        };
        let bucket = input.param("Bucket").unwrap_or_default();
        let key = input.param("Key").unwrap_or_default();
        if meta.name == "SelectObjectContent" {
            // The object is read as GetObject reads it, with the same SSE-C headers.
            let read = OpInput {
                method: "GET".into(),
                query: vec![],
                body: Value::Null,
                raw: Default::default(),
                ..input.clone()
            };
            let object = self.objects.serve(ctx, "GetObject", bucket, key, &read)?;
            let Body::Bytes { data, .. } = object.body else {
                return Ok(object);
            };
            return select::select(&input.raw, &data);
        }
        self.objects
            .serve(ctx, object_op(meta.name, &input), bucket, key, &input)
    }
}
