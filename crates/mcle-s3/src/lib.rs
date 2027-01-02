//! The S3 object API on the shared object engine, for the S3-compatible stores (AWS S3 and IBM
//! Cloud Object Storage). Buckets stay with each facade; it answers the [`Buckets`] questions.

#![forbid(unsafe_code)]

pub mod chunked;
pub mod lifecycle;
pub mod md5;
mod objects;
pub mod points;
pub mod protect;

use mcle_engine_object::{ObjectEngine, Versioning};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::Clock;
use mcle_sdk::{CloudError, Host, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use std::sync::Arc;

pub const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// Server-side encryption reported for objects; the data itself is stored as it came.
#[derive(Clone, Debug)]
pub struct Encryption {
    pub algorithm: String,
    /// KMS key, for `aws:kms`.
    pub key: Option<String>,
    pub bucket_key: bool,
}

/// What the object API needs to know about a facade's buckets.
pub trait Buckets: Send + Sync {
    /// The bucket's key in the object engine, or the facade's `NoSuchBucket` error.
    fn key(&self, ctx: &RequestContext, bucket: &str) -> Result<String, CloudError>;
    fn versioning(&self, ctx: &RequestContext, bucket: &str) -> Versioning;
    /// The bucket's lifecycle configuration, applied before each object request.
    fn lifecycle(&self, _ctx: &RequestContext, _bucket: &str) -> Option<Value> {
        None
    }
    /// The bucket's default encryption; `None` where the service does not report any.
    fn encryption(&self, _ctx: &RequestContext, _bucket: &str) -> Option<Encryption> {
        None
    }
    /// Adds the facade's own fields to a new version's meta, or refuses the request.
    fn new_object(
        &self,
        _ctx: &RequestContext,
        _bucket: &str,
        _input: &OpInput,
        _meta: &mut Value,
    ) -> Result<(), CloudError> {
        Ok(())
    }
    /// Whether archived versions must be restored before they are read.
    fn enforces_archive(&self) -> bool {
        false
    }
    /// Objects created, removed or retagged by a request or by lifecycle expiration.
    fn changed(&self, _ctx: &RequestContext, _bucket: &str, _changes: Vec<Change>) {}
}

/// An object change, named as S3 event notifications name it (`ObjectCreated:Put`,
/// `ObjectRemoved:DeleteMarkerCreated`, `LifecycleExpiration:Delete`, …).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub event: &'static str,
    pub key: String,
    pub version: Option<String>,
    pub size: Option<u64>,
    pub etag: Option<String>,
}

pub struct S3Objects {
    clock: Arc<dyn Clock>,
    objects: ObjectEngine,
    buckets: Arc<dyn Buckets>,
}

impl S3Objects {
    pub fn new(host: &Host, buckets: Arc<dyn Buckets>) -> Self {
        S3Objects {
            clock: host.clock.clone(),
            objects: ObjectEngine::new(host),
            buckets,
        }
    }

    pub fn engine(&self) -> &ObjectEngine {
        &self.objects
    }

    pub fn buckets(&self) -> &dyn Buckets {
        self.buckets.as_ref()
    }
}

pub fn err(kind: ErrorKind, code: &str, msg: &str) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn xml_output(status: u16, data: String) -> OpOutput {
    OpOutput {
        status,
        headers: vec![],
        body: Body::Text {
            content_type: "text/xml".into(),
            data,
        },
    }
}

/// `key=value&…` (the `x-amz-tagging` header) as an S3 TagSet.
pub fn tag_set(header: Option<&str>) -> Value {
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

pub fn tags_from_body(body: &Value) -> Value {
    match body.pointer("/Tagging/TagSet/Tag") {
        Some(Value::Array(a)) => json!(a),
        Some(one @ Value::Object(_)) => json!([one]),
        _ => json!([]),
    }
}
