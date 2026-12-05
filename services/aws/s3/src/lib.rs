#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod objects;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_object::ObjectEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// Buckets and their sub-resources are generic CRUD; objects are the object engine's.
pub struct S3 {
    generic: GenericCrudFacade,
    host: Host,
    objects: ObjectEngine,
    /// Objects as stored before the object engine; moved into it on first use of a bucket.
    legacy: Store<Value>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(S3 {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        objects: ObjectEngine::new(host),
        legacy: Store::new(host.state.clone(), "aws-s3-objects"),
    })
}

fn err(kind: ErrorKind, code: &str, msg: &str) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

/// `key=value&…` (the `x-amz-tagging` header) as an S3 TagSet.
fn tag_set(header: Option<&str>) -> Value {
    let tags: Vec<Value> = header
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            json!({"Key": mcle_sdk::util::percent_decode(k), "Value": mcle_sdk::util::percent_decode(v)})
        })
        .collect();
    json!(tags)
}

fn tags_from_body(body: &Value) -> Value {
    match body.pointer("/Tagging/TagSet/Tag") {
        Some(Value::Array(a)) => json!(a),
        Some(one @ Value::Object(_)) => json!([one]),
        _ => json!([]),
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
    fn scope(ctx: &RequestContext) -> (String, String) {
        match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        }
    }

    /// Lifecycle rules go through the generic facade; the transition size default is a header,
    /// kept on the bucket and echoed on every lifecycle response.
    async fn lifecycle(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        const HEADER: &str = "x-amz-transition-default-minimum-object-size";
        let (account, region) = Self::scope(ctx);
        let id = format!(
            "{account}/{region}/{}",
            input.param("Bucket").unwrap_or_default()
        );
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

    pub(crate) fn check_bucket(
        &self,
        ctx: &RequestContext,
        bucket: &str,
    ) -> Result<(), CloudError> {
        let (account, region) = Self::scope(ctx);
        self.generic
            .engine()
            .get(
                &ctx.sandbox,
                "bucket",
                &format!("{account}/{region}/{bucket}"),
            )
            .map(|_| ())
            .ok_or_else(|| {
                err(
                    ErrorKind::NotFound,
                    "NoSuchBucket",
                    "The specified bucket does not exist",
                )
            })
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
            self.adopt_legacy(ctx, &bucket);
            let key = Self::bucket_key(ctx, &bucket);
            if !self.objects.is_empty(&ctx.sandbox, &key) {
                return Err(err(
                    ErrorKind::Conflict,
                    "BucketNotEmpty",
                    "The bucket you tried to delete is not empty",
                )
                .with_status(409));
            }
            let out = self.generic.serve(ctx, meta, input).await?;
            self.objects.purge(&ctx.sandbox, &key);
            return Ok(out);
        }
        if matches!(
            meta.name,
            "PutBucketLifecycleConfiguration" | "GetBucketLifecycleConfiguration"
        ) {
            return self.lifecycle(ctx, meta, input).await;
        }
        if meta.crud.is_some() {
            return self.generic.serve(ctx, meta, input).await;
        }
        self.object_op(ctx, object_op(meta.name, &input), &input)
    }
}
