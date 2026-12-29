#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::{query::xml_output, xml::escape};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const NS: &str = "http://awss3control.amazonaws.com/doc/2018-08-20/";

/// S3 Control's tagging API for general purpose buckets. The tags are the bucket's own
/// (`GetBucketTagging` sees the same set), kept on the S3 bucket record.
pub struct S3Control {
    engine: CrudEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(S3Control {
        engine: CrudEngine::new(host),
    })
}

fn err(kind: ErrorKind, code: &str, msg: &str) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

/// The bucket's tags whichever way they were stored: from `PutBucketTagging` XML
/// (`TagSet.Tag`) or from `CreateBucket` (`TagSet` as a list).
fn bucket_tags(rec: &CrudRecord) -> Vec<Value> {
    match rec.body.pointer("/Tagging/TagSet") {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::Object(o)) => match o.get("Tag") {
            Some(Value::Array(a)) => a.clone(),
            Some(one @ Value::Object(_)) => vec![one.clone()],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn request_tags(body: &Value) -> Vec<Value> {
    let tags = body
        .get("Tags")
        .or_else(|| body.as_object()?.values().find_map(|v| v.get("Tags")));
    match tags.and_then(|t| t.get("Tag").or(Some(t))) {
        Some(Value::Array(a)) => a.clone(),
        Some(one @ Value::Object(o)) if o.contains_key("Key") => vec![one.clone()],
        _ => Vec::new(),
    }
}

fn key_of(t: &Value) -> &str {
    t["Key"].as_str().unwrap_or_default()
}

impl S3Control {
    fn bucket(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let id = Self::bucket_id(ctx, input)?;
        self.engine.get(&ctx.sandbox, "bucket", &id).ok_or_else(|| {
            err(
                ErrorKind::NotFound,
                "NoSuchBucket",
                "The specified bucket does not exist",
            )
        })
    }

    fn bucket_id(ctx: &RequestContext, input: &OpInput) -> Result<String, CloudError> {
        let arn = input
            .param("ResourceArn")
            .map(mcle_sdk::util::percent_decode)
            .unwrap_or_default();
        let Some(name) = arn
            .strip_prefix("arn:")
            .and_then(|r| r.split_once(":s3:::"))
            .map(|(_, n)| n)
            .filter(|n| !n.is_empty() && !n.contains('/'))
        else {
            return Err(err(
                ErrorKind::InvalidArgument,
                "InvalidRequest",
                "Only general purpose bucket ARNs can be tagged here.",
            ));
        };
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Ok(format!("{account}/{region}/{name}"))
    }

    fn save(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        tags: Vec<Value>,
    ) -> Result<(), CloudError> {
        let mut body = rec.body.clone();
        if tags.is_empty() {
            if let Some(o) = body.as_object_mut() {
                o.remove("Tagging");
            }
        } else {
            body["Tagging"] = json!({"TagSet": tags});
        }
        self.engine.replace(&ctx.sandbox, rec, body).map(|_| ())
    }
}

#[async_trait::async_trait]
impl ServiceFacade for S3Control {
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
        // S3 changes the same record when the bucket is configured.
        let _record = self
            .engine
            .lock(&ctx.sandbox, "bucket", &Self::bucket_id(ctx, &input)?);
        match meta.name {
            "ListTagsForResource" => {
                let rec = self.bucket(ctx, &input)?;
                let tags: String = bucket_tags(&rec)
                    .iter()
                    .map(|t| {
                        format!(
                            "<Tag><Key>{}</Key><Value>{}</Value></Tag>",
                            escape(key_of(t)),
                            escape(t["Value"].as_str().unwrap_or_default())
                        )
                    })
                    .collect();
                Ok(xml_output(
                    200,
                    format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                         <ListTagsForResourceResult xmlns=\"{NS}\"><Tags>{tags}</Tags></ListTagsForResourceResult>"
                    ),
                ))
            }
            "TagResource" => {
                let rec = self.bucket(ctx, &input)?;
                let mut tags = bucket_tags(&rec);
                for t in request_tags(&input.body) {
                    tags.retain(|x| key_of(x) != key_of(&t));
                    tags.push(json!({"Key": key_of(&t), "Value": t["Value"].as_str().unwrap_or_default()}));
                }
                self.save(ctx, rec, tags)?;
                Ok(OpOutput::empty(204))
            }
            "UntagResource" => {
                let rec = self.bucket(ctx, &input)?;
                let drop: Vec<&str> = input
                    .query
                    .iter()
                    .filter(|(k, _)| k == "tagKeys")
                    .map(|(_, v)| v.as_str())
                    .collect();
                let mut tags = bucket_tags(&rec);
                tags.retain(|t| !drop.contains(&key_of(t)));
                self.save(ctx, rec, tags)?;
                Ok(OpOutput::empty(204))
            }
            other => Err(err(
                ErrorKind::NotImplemented,
                "NotImplemented",
                &format!("{other} is not implemented"),
            )),
        }
    }
}
