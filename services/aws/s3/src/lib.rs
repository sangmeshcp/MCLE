#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine;
use mcle_cloud_aws::{md5, query::xml_output, xml::escape};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::{Rfc2822, Rfc3339};

const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// Buckets and their sub-resources are generic CRUD; objects (small, in memory) are served here.
pub struct S3 {
    generic: GenericCrudFacade,
    host: Host,
    objects: Store<Value>,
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
        objects: Store::new(host.state.clone(), "aws-s3-objects"),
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

    fn check_bucket(&self, ctx: &RequestContext, bucket: &str) -> Result<(), CloudError> {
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

    fn key(ctx: &RequestContext, bucket: &str, key: &str) -> String {
        format!("{}/{bucket}/{key}", Self::scope(ctx).0)
    }

    fn get(&self, ctx: &RequestContext, bucket: &str, key: &str) -> Result<Value, CloudError> {
        self.check_bucket(ctx, bucket)?;
        self.objects
            .get(&ctx.sandbox, &Self::key(ctx, bucket, key))
            .ok_or_else(|| {
                err(
                    ErrorKind::NotFound,
                    "NoSuchKey",
                    "The specified key does not exist.",
                )
            })
    }

    fn headers(obj: &Value) -> Vec<(String, String)> {
        let mut h = vec![
            (
                "etag".to_string(),
                obj["ETag"].as_str().unwrap_or_default().to_string(),
            ),
            (
                "last-modified".to_string(),
                obj["LastModifiedHttp"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            ),
            (
                "content-type".to_string(),
                obj["ContentType"]
                    .as_str()
                    .unwrap_or("binary/octet-stream")
                    .to_string(),
            ),
            ("accept-ranges".to_string(), "bytes".to_string()),
        ];
        for k in [
            "CacheControl",
            "ContentEncoding",
            "ContentDisposition",
            "ContentLanguage",
        ] {
            if let Some(v) = obj[k].as_str() {
                let name = match k {
                    "CacheControl" => "cache-control",
                    "ContentEncoding" => "content-encoding",
                    "ContentDisposition" => "content-disposition",
                    _ => "content-language",
                };
                h.push((name.into(), v.into()));
            }
        }
        for (k, v) in obj["Metadata"].as_object().into_iter().flatten() {
            h.push((
                format!("x-amz-meta-{k}"),
                v.as_str().unwrap_or_default().to_string(),
            ));
        }
        let tags = obj["Tags"].as_array().map(Vec::len).unwrap_or(0);
        if tags > 0 {
            h.push(("x-amz-tagging-count".into(), tags.to_string()));
        }
        h
    }

    fn put(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        data: &[u8],
        input: &OpInput,
        base: Option<&Value>,
    ) -> Result<Value, CloudError> {
        self.check_bucket(ctx, bucket)?;
        let now = self.host.clock.now();
        let etag = format!("\"{}\"", md5::hex(data));
        let header = |h: &str| input.header(h).map(str::to_string);
        let mut metadata = serde_json::Map::new();
        for (k, v) in &input.headers {
            if let Some(m) = k.to_ascii_lowercase().strip_prefix("x-amz-meta-") {
                metadata.insert(m.to_string(), json!(v));
            }
        }
        let copy_meta =
            base.is_some() && input.header("x-amz-metadata-directive") != Some("REPLACE");
        let obj = json!({
            "Key": key,
            "ETag": etag,
            "Size": data.len(),
            "ContentType": if copy_meta { base.and_then(|b| b["ContentType"].as_str()).map(str::to_string) } else { header("content-type") }.unwrap_or_else(|| "binary/octet-stream".into()),
            "CacheControl": header("cache-control"),
            "ContentEncoding": header("content-encoding").and_then(|e| mcle_cloud_aws::chunked::content_encoding(&e)),
            "ContentDisposition": header("content-disposition"),
            "ContentLanguage": header("content-language"),
            "Metadata": if copy_meta { base.map(|b| b["Metadata"].clone()).unwrap_or(json!({})) } else { json!(metadata) },
            "Tags": if input.header("x-amz-tagging").is_some() { tag_set(input.header("x-amz-tagging")) } else { base.map(|b| b["Tags"].clone()).unwrap_or(json!([])) },
            "StorageClass": header("x-amz-storage-class").unwrap_or_else(|| "STANDARD".into()),
            "LastModified": now.format(&Rfc3339).unwrap_or_default(),
            "LastModifiedHttp": now.format(&Rfc2822).unwrap_or_default().replace("+0000", "GMT"),
            "Data": base64::engine::general_purpose::STANDARD.encode(data),
        });
        self.objects
            .put(&ctx.sandbox, &Self::key(ctx, bucket, key), &obj)?;
        Ok(obj)
    }

    fn objects(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let bucket = input.param("Bucket").unwrap_or_default().to_string();
        let key = input.param("Key").unwrap_or_default().to_string();
        let store_key = Self::key(ctx, &bucket, &key);
        // `PUT /{Bucket}/{Key+}` is CopyObject only with x-amz-copy-source.
        let op = if op == "CopyObject" && input.header("x-amz-copy-source").is_none() {
            "PutObject"
        } else {
            op
        };
        Ok(match op {
            "PutObject" => {
                let data = if mcle_cloud_aws::chunked::is_chunked(&input.headers) {
                    mcle_cloud_aws::chunked::decode(&input.raw).ok_or_else(|| {
                        CloudError::invalid("malformed aws-chunked body")
                            .with_code("IncompleteBody")
                    })?
                } else {
                    input.raw.to_vec()
                };
                let obj = self.put(ctx, &bucket, &key, &data, input, None)?;
                OpOutput::empty(200).with_header("etag", obj["ETag"].as_str().unwrap_or_default())
            }
            "CopyObject" => {
                let src = mcle_sdk::util::percent_decode(
                    input.header("x-amz-copy-source").unwrap_or_default(),
                );
                let src = src.trim_start_matches('/');
                let (sb, sk) = src.split_once('/').unwrap_or((src, ""));
                let source = self.get(ctx, sb, sk.split('?').next().unwrap_or(sk))?;
                let data = base64::engine::general_purpose::STANDARD
                    .decode(source["Data"].as_str().unwrap_or_default())
                    .unwrap_or_default();
                let obj = self.put(ctx, &bucket, &key, &data, input, Some(&source))?;
                xml_output(200, format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CopyObjectResult xmlns=\"{NS}\"><LastModified>{}</LastModified><ETag>{}</ETag></CopyObjectResult>",
                    obj["LastModified"].as_str().unwrap_or_default(), escape(obj["ETag"].as_str().unwrap_or_default())
                ))
            }
            "GetObject" | "HeadObject" => {
                let obj = self.get(ctx, &bucket, &key)?;
                let data = base64::engine::general_purpose::STANDARD
                    .decode(obj["Data"].as_str().unwrap_or_default())
                    .unwrap_or_default();
                let mut headers = Self::headers(&obj);
                let ct = headers
                    .iter()
                    .find(|(k, _)| k == "content-type")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                headers.retain(|(k, _)| k != "content-type");
                let mut out = OpOutput {
                    status: 200,
                    headers,
                    body: if op == "GetObject" {
                        Body::Bytes {
                            content_type: ct.clone(),
                            data: data.into(),
                        }
                    } else {
                        Body::Empty
                    },
                };
                if op == "HeadObject" {
                    out.headers.push(("content-type".into(), ct));
                    out.headers
                        .push(("content-length".into(), obj["Size"].to_string()));
                }
                out
            }
            "DeleteObject" => {
                self.check_bucket(ctx, &bucket)?;
                self.objects.delete(&ctx.sandbox, &store_key);
                OpOutput::empty(204)
            }
            "GetObjectTagging" => {
                let obj = self.get(ctx, &bucket, &key)?;
                let tags: String = obj["Tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| {
                        format!(
                            "<Tag><Key>{}</Key><Value>{}</Value></Tag>",
                            escape(t["Key"].as_str().unwrap_or_default()),
                            escape(t["Value"].as_str().unwrap_or_default())
                        )
                    })
                    .collect();
                xml_output(200, format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Tagging xmlns=\"{NS}\"><TagSet>{tags}</TagSet></Tagging>"))
            }
            "PutObjectTagging" | "DeleteObjectTagging" => {
                let mut obj = self.get(ctx, &bucket, &key)?;
                obj["Tags"] = if op == "PutObjectTagging" {
                    tags_from_body(&input.body)
                } else {
                    json!([])
                };
                self.objects.put(&ctx.sandbox, &store_key, &obj)?;
                OpOutput::empty(if op == "PutObjectTagging" { 200 } else { 204 })
            }
            "ListObjectsV2" | "ListObjects" => {
                self.check_bucket(ctx, &bucket)?;
                let prefix = input.query("prefix").unwrap_or_default();
                let owner = format!("{}/{bucket}/", Self::scope(ctx).0);
                let mut items: Vec<Value> = self
                    .objects
                    .list(&ctx.sandbox, &owner)
                    .into_iter()
                    .map(|(_, o)| o)
                    .filter(|o| o["Key"].as_str().is_some_and(|k| k.starts_with(prefix)))
                    .collect();
                items.sort_by(|a, b| a["Key"].as_str().cmp(&b["Key"].as_str()));
                let contents: String = items.iter().map(|o| format!(
                    "<Contents><Key>{}</Key><LastModified>{}</LastModified><ETag>{}</ETag><Size>{}</Size><StorageClass>{}</StorageClass></Contents>",
                    escape(o["Key"].as_str().unwrap_or_default()), o["LastModified"].as_str().unwrap_or_default(), escape(o["ETag"].as_str().unwrap_or_default()), o["Size"], o["StorageClass"].as_str().unwrap_or("STANDARD")
                )).collect();
                let count = if op == "ListObjectsV2" {
                    format!("<KeyCount>{}</KeyCount>", items.len())
                } else {
                    String::new()
                };
                xml_output(200, format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult xmlns=\"{NS}\"><Name>{}</Name><Prefix>{}</Prefix>{count}<MaxKeys>1000</MaxKeys><IsTruncated>false</IsTruncated>{contents}</ListBucketResult>",
                    escape(&bucket), escape(prefix)
                ))
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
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
            let bucket = input.param("Bucket").unwrap_or_default();
            let owner = format!("{}/{bucket}/", Self::scope(ctx).0);
            if !self.objects.list(&ctx.sandbox, &owner).is_empty() {
                return Err(err(
                    ErrorKind::Conflict,
                    "BucketNotEmpty",
                    "The bucket you tried to delete is not empty",
                ));
            }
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
        self.objects(ctx, meta.name, &input)
    }
}
