#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod lens;
mod points;

use mcle_cloud_aws::{query::xml_output, xml::escape};
use mcle_engine_crud::CrudEngine;
use mcle_s3::points::Points;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const NS: &str = "http://awss3control.amazonaws.com/doc/2018-08-20/";

/// S3 Control: bucket and access point tags, access points and Storage Lens configurations.
/// A bucket's tags are its own (`GetBucketTagging` sees the same set), kept on the S3 record.
pub struct S3Control {
    host: Host,
    engine: CrudEngine,
    points: Points,
    lens: Store<Value>,
    requests: Store<Value>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(S3Control {
        host: host.clone(),
        engine: CrudEngine::new(host),
        points: Points::new(host),
        lens: Store::new(host.state.clone(), "aws-s3control-storage-lens"),
        requests: Store::new(host.state.clone(), "aws-s3control-requests"),
    })
}

/// One request's view of the service: who asked, and where.
struct Control<'a> {
    service: &'a S3Control,
    sb: SandboxId,
    account: String,
    region: String,
}

impl std::ops::Deref for Control<'_> {
    type Target = S3Control;
    fn deref(&self) -> &S3Control {
        self.service
    }
}

fn invalid(code: &str, msg: &str) -> CloudError {
    err(ErrorKind::InvalidArgument, code, msg).with_status(400)
}

fn not_found(code: &str, msg: &str) -> CloudError {
    err(ErrorKind::NotFound, code, msg).with_status(404)
}

fn el(name: &str, value: &str) -> String {
    format!("<{name}>{}</{name}>", escape(value))
}

fn opt_el(name: &str, value: &Value) -> String {
    value.as_str().map(|v| el(name, v)).unwrap_or_default()
}

/// The members of an XML list element, which parse as one object or an array.
fn list(parent: Option<&Value>, member: &str) -> Vec<Value> {
    match parent.and_then(|p| p.get(member).or(Some(p))) {
        Some(Value::Array(a)) => a.clone(),
        Some(one @ Value::Object(_)) => vec![one.clone()],
        _ => Vec::new(),
    }
}

fn xml_document(document: String) -> OpOutput {
    xml_output(
        200,
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>{document}"),
    )
}

fn xml(root: &str, body: String) -> OpOutput {
    xml_document(format!("<{root} xmlns=\"{NS}\">{body}</{root}>"))
}

impl Control<'_> {
    fn now(&self) -> String {
        let t = self.host.clock.now();
        let t = t.replace_nanosecond(0).unwrap_or(t);
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }

    /// One page of `all` by key, and the `NextToken` element when there is more.
    fn page(
        &self,
        mut all: Vec<(String, Value)>,
        input: &OpInput,
    ) -> Result<(Vec<Value>, String), CloudError> {
        all.sort_by(|a, b| a.0.cmp(&b.0));
        let max = match input.query("maxResults") {
            Some(n) => n
                .parse()
                .ok()
                .filter(|n| (1..=1000).contains(n))
                .ok_or_else(|| invalid("InvalidRequest", "MaxResults is out of range"))?,
            None => 1000,
        };
        if let Some(after) = input.query("nextToken") {
            let after = mcle_sdk::util::percent_decode(after);
            all.retain(|(k, _)| *k > after);
        }
        let more = all.len() > max;
        all.truncate(max);
        let next = match all.last() {
            Some((k, _)) if more => el("NextToken", k),
            _ => String::new(),
        };
        Ok((all.into_iter().map(|(_, v)| v).collect(), next))
    }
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

fn tags_xml(tags: &[Value]) -> OpOutput {
    let tags: String = tags
        .iter()
        .map(|t| {
            format!(
                "<Tag>{}{}</Tag>",
                el("Key", key_of(t)),
                el("Value", t["Value"].as_str().unwrap_or_default())
            )
        })
        .collect();
    xml("ListTagsForResourceResult", format!("<Tags>{tags}</Tags>"))
}

fn add_tags(tags: &mut Vec<Value>, body: &Value) {
    for t in request_tags(body) {
        tags.retain(|x| key_of(x) != key_of(&t));
        tags.push(json!({"Key": key_of(&t), "Value": t["Value"].as_str().unwrap_or_default()}));
    }
}

fn drop_tags(tags: &mut Vec<Value>, input: &OpInput) {
    let drop: Vec<&str> = input
        .query
        .iter()
        .filter(|(k, _)| k == "tagKeys")
        .map(|(_, v)| v.as_str())
        .collect();
    tags.retain(|t| !drop.contains(&key_of(t)));
}

impl Control<'_> {
    /// Tags of an access point or Storage Lens configuration, named by ARN.
    fn tags(&self, op: &str, arn: &str, input: &OpInput) -> Result<OpOutput, CloudError> {
        let name = arn.rsplit('/').next().unwrap_or_default();
        let lens = arn.contains(":storage-lens/");
        let key = match lens {
            true => format!("{}/{name}", self.account),
            false => self.point_key(name),
        };
        let store = if lens {
            &self.service.lens
        } else {
            &self.service.points.access
        };
        let mut record = store
            .get(&self.sb, &key)
            .filter(|r| r["Arn"] == arn)
            .ok_or_else(|| not_found("NoSuchResource", "The specified resource does not exist"))?;
        let mut tags = record["Tags"].as_array().cloned().unwrap_or_default();
        match op {
            "ListTagsForResource" => return Ok(tags_xml(&tags)),
            "TagResource" => add_tags(&mut tags, &input.body),
            _ => drop_tags(&mut tags, input),
        }
        record["Tags"] = json!(tags);
        store.put(&self.sb, &key, &record)?;
        Ok(OpOutput::empty(204))
    }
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
                "Only buckets, access points and Storage Lens configurations can be tagged here.",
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
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let control = Control {
            service: self,
            sb: ctx.sandbox.clone(),
            account,
            region,
        };
        if meta.name.contains("StorageLens") {
            return control.storage_lens(meta.name, &input);
        }
        if meta.name.contains("MultiRegion") {
            return control.multi_region_points(meta.name, &input);
        }
        if meta.name.contains("AccessPoint") {
            return control.access_points(meta.name, &input);
        }
        let arn = input
            .param("ResourceArn")
            .map(mcle_sdk::util::percent_decode)
            .unwrap_or_default();
        if arn.contains(":accesspoint/") || arn.contains(":storage-lens/") {
            return control.tags(meta.name, &arn, &input);
        }
        // S3 changes the same record when the bucket is configured.
        let _record = self
            .engine
            .lock(&ctx.sandbox, "bucket", &Self::bucket_id(ctx, &input)?);
        match meta.name {
            "ListTagsForResource" => Ok(tags_xml(&bucket_tags(&self.bucket(ctx, &input)?))),
            "TagResource" | "UntagResource" => {
                let rec = self.bucket(ctx, &input)?;
                let mut tags = bucket_tags(&rec);
                match meta.name {
                    "TagResource" => add_tags(&mut tags, &input.body),
                    _ => drop_tags(&mut tags, &input),
                }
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
