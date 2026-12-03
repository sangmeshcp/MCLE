//! Objects: bytes and `opc-meta-*` metadata, keyed `<bucket>/<name>` in the shared CRUD store.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_cloud_oci::hash::md5;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{Body, CloudError, Host, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use time::OffsetDateTime;

const OBJECT: &str = "oci.object";

pub struct Objects {
    engine: CrudEngine,
    host: Host,
}

fn not_found(bucket: &str, name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("The object '{name}' was not found in the bucket '{bucket}'"),
    )
    .with_code("ObjectNotFound")
}

/// RFC 7231 date, as `last-modified` carries it.
fn http_date(t: OffsetDateTime) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[t.weekday().number_days_from_monday() as usize],
        t.day(),
        MONTHS[t.month() as usize - 1],
        t.year(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Response headers describing a stored object.
fn headers(out: OpOutput, o: &Value) -> OpOutput {
    let mut out = out
        .with_header(
            "content-type",
            o["contentType"].as_str().unwrap_or_default(),
        )
        .with_header("content-md5", o["md5"].as_str().unwrap_or_default())
        .with_header("etag", o["etag"].as_str().unwrap_or_default())
        .with_header(
            "last-modified",
            o["lastModified"].as_str().unwrap_or_default(),
        )
        .with_header("storage-tier", "Standard");
    for (k, v) in o["metadata"].as_object().into_iter().flatten() {
        out = out.with_header(format!("opc-meta-{k}"), v.as_str().unwrap_or_default());
    }
    out
}

impl Objects {
    pub fn new(host: &Host) -> Self {
        Self {
            engine: CrudEngine::new(host),
            host: host.clone(),
        }
    }

    fn names(input: &OpInput) -> (String, String) {
        (
            input.param("bucketName").unwrap_or_default().to_string(),
            input.param("objectName").unwrap_or_default().to_string(),
        )
    }

    fn record(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, OBJECT, &format!("{bucket}/{name}"))
            .ok_or_else(|| not_found(bucket, name))
    }

    /// Objects in `bucket`, by name.
    pub fn in_bucket(&self, ctx: &RequestContext, bucket: &str) -> Vec<Value> {
        let mut v: Vec<Value> = self
            .engine
            .list(&ctx.sandbox, OBJECT, bucket)
            .into_iter()
            .filter(|r| r.parent == bucket)
            .map(|r| r.body)
            .collect();
        v.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        v
    }

    pub fn put(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let (bucket, name) = Self::names(input);
        let data = &input.raw[..];
        let mut metadata = Map::new();
        for (k, v) in &input.headers {
            if let Some(m) = k.to_ascii_lowercase().strip_prefix("opc-meta-") {
                metadata.insert(m.to_string(), json!(v));
            }
        }
        let header = |h: &str| {
            input
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(h))
                .map(|(_, v)| v.clone())
        };
        let now = self.host.clock.now();
        let md5 = B64.encode(md5(data));
        let o = json!({
            "name": name,
            "size": data.len(),
            "md5": md5,
            "etag": self.host.ids.uuid(),
            "contentType": header("content-type").unwrap_or_else(|| "application/octet-stream".into()),
            "contentEncoding": header("content-encoding"),
            "contentLanguage": header("content-language"),
            "contentDisposition": header("content-disposition"),
            "cacheControl": header("cache-control"),
            "metadata": metadata,
            "timeCreated": mcle_cloud_oci::ts(now),
            "lastModified": http_date(now),
            "data": B64.encode(data),
        });
        let id = format!("{bucket}/{name}");
        match self.engine.get(&ctx.sandbox, OBJECT, &id) {
            Some(r) => {
                self.engine.replace(&ctx.sandbox, r, o.clone())?;
            }
            None => {
                let t = CrudTarget {
                    id: id.clone(),
                    name: id,
                    parent: bucket,
                };
                self.engine.create(&ctx.sandbox, OBJECT, &t, o.clone())?;
            }
        }
        Ok(OpOutput::empty(200)
            .with_header("opc-content-md5", md5)
            .with_header("etag", o["etag"].as_str().unwrap_or_default())
            .with_header(
                "last-modified",
                o["lastModified"].as_str().unwrap_or_default(),
            ))
    }

    pub fn head(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let (bucket, name) = Self::names(input);
        let o = self.record(ctx, &bucket, &name)?.body;
        Ok(headers(OpOutput::empty(200), &o).with_header("content-length", o["size"].to_string()))
    }

    pub fn get(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let (bucket, name) = Self::names(input);
        let o = self.record(ctx, &bucket, &name)?.body;
        let data = B64
            .decode(o["data"].as_str().unwrap_or_default())
            .unwrap_or_default();
        let mut out = OpOutput::empty(200);
        out.body = Body::Bytes {
            content_type: o["contentType"]
                .as_str()
                .unwrap_or("application/octet-stream")
                .into(),
            data: data.into(),
        };
        Ok(headers(out, &o))
    }

    pub fn delete(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let (bucket, name) = Self::names(input);
        let rec = self.record(ctx, &bucket, &name)?;
        self.engine.delete(&ctx.sandbox, OBJECT, &rec.id);
        Ok(OpOutput::empty(204))
    }

    pub fn list(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let bucket = input.param("bucketName").unwrap_or_default();
        let prefix = input.query("prefix").unwrap_or_default();
        let objects: Vec<Value> = self
            .in_bucket(ctx, bucket)
            .into_iter()
            .filter(|o| o["name"].as_str().unwrap_or_default().starts_with(prefix))
            .map(|o| {
                json!({
                    "name": o["name"],
                    "size": o["size"],
                    "md5": o["md5"],
                    "etag": o["etag"],
                    "timeCreated": o["timeCreated"],
                    "timeModified": o["timeCreated"],
                    "storageTier": "Standard",
                })
            })
            .collect();
        OpOutput::json(json!({"objects": objects, "prefixes": []}))
    }
}
