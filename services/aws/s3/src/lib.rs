#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod acl;
mod metrics;
mod notify;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_engine_object::{Entry, ObjectEngine, Version, Versioning, NULL_VERSION};
use mcle_engine_queue::QueueEngine;
use mcle_s3::{err, Buckets, Change, S3Objects};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use notify::{Bucket, Notifier};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Buckets and their sub-resources are generic CRUD; objects are the object engine's.
pub struct S3 {
    generic: GenericCrudFacade,
    objects: S3Objects,
    buckets: Arc<S3Buckets>,
    /// Serializes read-modify-write of sub-resources stored on the bucket record.
    bucket_writes: tokio::sync::Mutex<()>,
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
        bucket_writes: tokio::sync::Mutex::new(()),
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

impl S3 {
    /// Lifecycle rules go through the generic facade; the transition size default is a header,
    /// kept on the bucket and echoed on every lifecycle response.
    async fn lifecycle(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        const HEADER: &str = "x-amz-transition-default-minimum-object-size";
        let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
        let requested = input.header(HEADER).map(str::to_string);
        let out = self.generic.serve(ctx, meta, input).await?;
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
        if meta.name == "DeleteBucket" {
            let bucket = input.param("Bucket").unwrap_or_default().to_string();
            let engine = self.objects.engine();
            let key = match self.objects.buckets().key(ctx, &bucket) {
                Ok(k) => k,
                Err(_) => return self.generic.serve(ctx, meta, input).await,
            };
            if !engine.is_empty(&ctx.sandbox, &key) {
                return Err(err(
                    ErrorKind::Conflict,
                    "BucketNotEmpty",
                    "The bucket you tried to delete is not empty",
                )
                .with_status(409));
            }
            let out = self.generic.serve(ctx, meta, input).await?;
            engine.purge(&ctx.sandbox, &key);
            return Ok(out);
        }
        let bucket_write = input.param("Key").is_none()
            && (meta.name.starts_with("Put") || meta.name.starts_with("Delete"));
        let _guard = match bucket_write {
            true => Some(self.bucket_writes.lock().await),
            false => None,
        };
        if matches!(
            meta.name,
            "PutBucketLifecycleConfiguration" | "GetBucketLifecycleConfiguration"
        ) {
            return self.lifecycle(ctx, meta, input).await;
        }
        if meta.name.contains("BucketMetricsConfiguration") {
            let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
            let engine = self.generic.engine();
            let rec = engine
                .get(&ctx.sandbox, "bucket", &id)
                .ok_or_else(no_such_bucket)?;
            let (body, out) = metrics::handle(
                meta.name,
                input.query("id").unwrap_or_default(),
                &input.raw,
                &rec.body,
            )?;
            if let Some(body) = body {
                engine.replace(&ctx.sandbox, rec, body)?;
            }
            return Ok(out);
        }
        if meta.name == "PutBucketAcl" {
            let id = record_id(ctx, input.param("Bucket").unwrap_or_default());
            let body = input.body.get("AccessControlPolicy").cloned();
            let policy = acl::policy(&input, body.as_ref().or(Some(&input.body)));
            let out = self.generic.serve(ctx, meta, input).await?;
            let engine = self.generic.engine();
            if let Some(rec) = engine.get(&ctx.sandbox, "bucket", &id) {
                let mut b = rec.body.clone();
                b["AccessControlPolicy"] = policy;
                engine.replace(&ctx.sandbox, rec, b)?;
            }
            return Ok(out);
        }
        if meta.name == "PutBucketNotificationConfiguration" {
            let bucket = input.param("Bucket").unwrap_or_default().to_string();
            let out = self.generic.serve(ctx, meta, input).await?;
            self.buckets.test_event(ctx, &bucket);
            return Ok(out);
        }
        if meta.crud.is_some() {
            return self.generic.serve(ctx, meta, input).await;
        }
        let bucket = input.param("Bucket").unwrap_or_default();
        let key = input.param("Key").unwrap_or_default();
        self.objects
            .serve(ctx, object_op(meta.name, &input), bucket, key, &input)
    }
}
