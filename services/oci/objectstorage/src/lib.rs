#![forbid(unsafe_code)]

mod events;
#[path = "../gen/mod.rs"]
pub mod gen;
mod objects;
mod par;
mod rules;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_pubsub::relay;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct ObjectStorage {
    generic: GenericCrudFacade,
    objects: objects::Objects,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let storage = Arc::new(ObjectStorage {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        objects: objects::Objects::new(host),
    });
    // Connector Hub writes objects through the bus, which belongs to the host the facade
    // holds, so the facade is held weakly.
    let handler = Arc::downgrade(&storage);
    relay::on(
        host,
        "objectstorage",
        "oci:objectstorage:PutObject",
        move |ctx, put| {
            let Some(storage) = handler.upgrade() else {
                return Ok(());
            };
            let text = |k: &str| put[k].as_str().unwrap_or_default().to_string();
            let (namespace, name) = (text("namespace"), text("bucket"));
            let Some(record) = storage
                .generic
                .engine()
                .list(&ctx.sandbox, "bucket", "")
                .into_iter()
                .find(|r| r.name == name && r.body["namespace"] == namespace.as_str())
            else {
                return Ok(());
            };
            let bucket = bucket_of(&namespace, &name, &record.body);
            let input = OpInput {
                method: "PUT".into(),
                path: String::new(),
                query: Vec::new(),
                path_params: vec![("objectName".into(), text("name"))],
                headers: Vec::new(),
                body: Value::Null,
                raw: B64.decode(text("data")).unwrap_or_default().into(),
            };
            storage
                .objects
                .serve(ctx, "PutObject", &bucket, &input)
                .map(|_| ())
        },
    );
    storage
}

fn bucket_of(namespace: &str, name: &str, record: &Value) -> objects::Bucket {
    objects::Bucket {
        namespace: namespace.to_string(),
        name: name.to_string(),
        versioning: objects::Bucket::versioning(record["versioning"].as_str()),
        id: record["id"].as_str().unwrap_or_default().to_string(),
        compartment: record["compartmentId"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        events: record["objectEventsEnabled"] == true,
        tier: record["storageTier"]
            .as_str()
            .unwrap_or("Standard")
            .to_string(),
    }
}

/// One change at a time to rules, policies and the namespace: each is read and written back.
fn turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn etag_mismatch() -> CloudError {
    CloudError::new(
        ErrorKind::Conflict,
        "The If-Match header does not match the bucket's etag.",
    )
    .with_code("NoEtagMatch")
    .with_status(412)
}

#[async_trait::async_trait]
impl ServiceFacade for ObjectStorage {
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
        if op == gen::op::GET_NAMESPACE {
            return Ok(OpOutput::json(Value::String(
                mcle_cloud_oci::DEFAULT_NAMESPACE.into(),
            )));
        }
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let name = meta.name;
        let object_op = matches!(
            name,
            "PutObject"
                | "GetObject"
                | "HeadObject"
                | "DeleteObject"
                | "ListObjects"
                | "ListObjectVersions"
                | "RenameObject"
                | "CreateMultipartUpload"
                | "UploadPart"
                | "CommitMultipartUpload"
                | "AbortMultipartUpload"
                | "ListMultipartUploads"
                | "ListMultipartUploadParts"
                | "UpdateObjectStorageTier"
                | "RestoreObjects"
                | "BatchDeleteObjects"
        );
        if name.ends_with("NamespaceMetadata") {
            let _turn = turn();
            let v = self.objects.namespace_metadata(ctx, name, &input)?;
            return Ok(OpOutput::json(v));
        }
        if name.ends_with("ViaPar") {
            return self.via_par(ctx, name, input).await;
        }
        let par_op = name.contains("PreauthenticatedRequest");
        if name.contains("WorkRequest") {
            return Ok(OpOutput::json(
                self.objects.work_request_op(ctx, name, &input)?,
            ));
        }
        let rule_op = name.contains("RetentionRule");
        let replication_op = name.contains("Replication") || name == "MakeBucketWritable";
        let policy_op = matches!(
            name,
            "PutObjectLifecyclePolicy" | "GetObjectLifecyclePolicy" | "DeleteObjectLifecyclePolicy"
        );
        match op {
            gen::op::CREATE_BUCKET => {
                valid_name(input.body_str("name").unwrap_or_default())?;
                supported_options(&input.body)?;
                return self.generic.dispatch(ctx, op, input).await;
            }
            gen::op::LIST_BUCKETS => {
                let out = self.generic.dispatch(ctx, op, input.clone()).await?;
                return page(out, &input);
            }
            _ => {}
        }
        let bucket_op = matches!(
            op,
            gen::op::GET_BUCKET | gen::op::UPDATE_BUCKET | gen::op::DELETE_BUCKET
        );
        let copy = op == gen::op::COPY_OBJECT;
        let head = op == gen::op::HEAD_BUCKET;
        if !(object_op
            || policy_op
            || bucket_op
            || rule_op
            || replication_op
            || copy
            || head
            || par_op)
        {
            return self.generic.dispatch(ctx, op, input).await;
        }
        let (found, record, bucket) = self.bucket(ctx, &input, None).await?;
        if object_op {
            let out = self.objects.serve(ctx, name, &bucket, &input)?;
            self.replicated(ctx, name, &bucket, &input).await?;
            return Ok(out);
        }
        if par_op {
            return self.objects.par_op(ctx, name, &bucket, &input);
        }
        if head {
            let etag = record["etag"].as_str().unwrap_or_default();
            return Ok(OpOutput::empty(200).with_header("etag", etag));
        }
        if rule_op {
            let _turn = turn();
            let v = self.objects.retention_op(ctx, name, &bucket, &input)?;
            return Ok(if v.is_null() {
                OpOutput::empty(204)
            } else {
                let etag = v["etag"].as_str().map(str::to_string);
                let out = OpOutput::json(v);
                match etag {
                    Some(e) => out.with_header("etag", e),
                    None => out,
                }
            });
        }
        if op == gen::op::CREATE_REPLICATION_POLICY {
            let dest = input.body["destinationBucketName"]
                .as_str()
                .unwrap_or_default();
            let (_, _, dest) = self.bucket(ctx, &input, Some(dest)).await?;
            let _turn = turn();
            let v = self
                .objects
                .create_replication(ctx, &bucket, &dest, &input)?;
            return Ok(OpOutput::json(v));
        }
        if replication_op {
            let _turn = turn();
            let v = self.objects.replication_op(ctx, name, &bucket, &input)?;
            return Ok(if v.is_null() {
                OpOutput::empty(204)
            } else {
                OpOutput::json(v)
            });
        }
        if copy {
            let target = input.body["destinationBucket"].as_str().unwrap_or_default();
            let (_, _, dest) = self.bucket(ctx, &input, Some(target)).await?;
            let (written, version) = self.objects.copy(ctx, &bucket, &dest, &input)?;
            self.objects
                .emit(ctx, &dest, events::CREATE, &written, &version);
            self.replicate(ctx, &dest, &input, &written).await?;
            let source = input.body["sourceObjectName"].as_str().unwrap_or_default();
            let wr = self
                .objects
                .copy_work_request(ctx, &bucket, &dest, source, &written)?;
            return Ok(OpOutput::empty(202).with_header(mcle_cloud_oci::ocid::WORK_REQUEST, wr));
        }
        if policy_op {
            let _turn = turn();
            let v = self.objects.serve_policy(ctx, name, &bucket, &input)?;
            return Ok(if v.is_null() {
                OpOutput::empty(204)
            } else {
                OpOutput::json(v)
            });
        }
        let etag = record["etag"].as_str().unwrap_or_default();
        if input
            .header("if-match")
            .is_some_and(|m| m.trim_matches('"') != etag)
        {
            return Err(etag_mismatch());
        }
        if op == gen::op::GET_BUCKET {
            let unchanged = input
                .header("if-none-match")
                .is_some_and(|m| m.trim_matches('"') == etag);
            if unchanged {
                return Ok(OpOutput::empty(304));
            }
            let mut record = record.clone();
            record["replicationEnabled"] =
                json!(self.objects.replication(&ctx.sandbox, &bucket).is_some());
            record["isReadOnly"] = json!(self
                .objects
                .replication_source(&ctx.sandbox, &bucket)
                .is_some());
            let wants = input.query("fields").unwrap_or_default();
            let (count, bytes) = self.objects.usage(ctx, &bucket);
            if wants.contains("approximateCount") {
                record["approximateCount"] = json!(count);
            }
            if wants.contains("approximateSize") {
                record["approximateSize"] = json!(bytes);
            }
            let mut out = found;
            out.body = Body::Json(record);
            return Ok(out);
        }
        if op == gen::op::UPDATE_BUCKET {
            if input
                .body_str("name")
                .is_some_and(|n| n != bucket.name.as_str())
            {
                return Err(invalid("MCLE does not support renaming a bucket."));
            }
            supported_options(&input.body)?;
            if input.body["storageTier"].is_string() {
                return Err(invalid("A bucket's storageTier cannot be changed."));
            }
            if input.body["versioning"] == "Enabled"
                && !self.objects.rules(&ctx.sandbox, &bucket).is_empty()
            {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    "Versioning cannot be enabled on a bucket with retention rules.",
                )
                .with_code("Conflict"));
            }
            // The etag is checked again where the update cannot be overtaken.
            let engine = self.generic.engine();
            let id = format!("{}/{}", bucket.namespace, bucket.name);
            let _record = engine.lock(&ctx.sandbox, "bucket", &id);
            if let Some(expected) = input.header("if-match") {
                let get = &gen::OPS[gen::op::GET_BUCKET.0 as usize];
                let now = self.generic.serve_now(ctx, get, input.clone())?;
                if matches!(&now.body, Body::Json(v) if v["etag"] != expected.trim_matches('"')) {
                    return Err(etag_mismatch());
                }
            }
            return self.generic.serve_now(ctx, meta, input);
        }
        if self
            .objects
            .replication_source(&ctx.sandbox, &bucket)
            .is_some()
        {
            return Err(CloudError::new(
                ErrorKind::Conflict,
                "Stop replication before deleting a replication destination bucket.",
            )
            .with_code("Conflict"));
        }
        if !self.objects.is_empty(ctx, &bucket) {
            return Err(CloudError::new(
                ErrorKind::Conflict,
                "Bucket is not empty. Delete all object versions and abort all multipart uploads before deleting this bucket.",
            )
            .with_code("BucketNotEmpty"));
        }
        let out = self.generic.dispatch(ctx, op, input).await?;
        self.objects.purge(ctx, &bucket);
        self.objects.forget(ctx, &bucket);
        Ok(out)
    }
}

impl ObjectStorage {
    /// The bucket the path names, or `other` in the same namespace.
    async fn bucket(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        other: Option<&str>,
    ) -> Result<(OpOutput, Value, objects::Bucket), CloudError> {
        let mut input = input.clone();
        if let Some(name) = other {
            for (k, v) in &mut input.path_params {
                if k == "bucketName" {
                    *v = name.to_string();
                }
            }
        }
        let found = self
            .generic
            .dispatch(ctx, gen::op::GET_BUCKET, input.clone())
            .await?;
        let record = match &found.body {
            Body::Json(v) => v.clone(),
            _ => Value::Null,
        };
        let bucket = bucket_of(
            input.param("namespaceName").unwrap_or_default(),
            input.param("bucketName").unwrap_or_default(),
            &record,
        );
        Ok((found, record, bucket))
    }

    /// An object operation made with a pre-authenticated request's URL instead of a signature.
    async fn via_par(
        &self,
        ctx: &RequestContext,
        name: &str,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (_, _, bucket) = self.bucket(ctx, &input, None).await?;
        // `…/o/` with no object name is the listing.
        let listing =
            name == "GetObjectViaPar" && input.param("objectName").unwrap_or_default().is_empty();
        let name = if listing { "ListObjectsViaPar" } else { name };
        let op = self.objects.check_par(ctx, name, &bucket, &mut input)?;
        let out = self.objects.serve(ctx, op, &bucket, &input)?;
        self.replicated(ctx, op, &bucket, &input).await?;
        Ok(out)
    }

    /// Copies the state of `name` to the bucket's replication destination, if it has one.
    async fn replicate(
        &self,
        ctx: &RequestContext,
        bucket: &objects::Bucket,
        input: &OpInput,
        name: &str,
    ) -> Result<(), CloudError> {
        let Some(policy) = self
            .objects
            .replication(&ctx.sandbox, bucket)
            .filter(|p| p["status"] == "ACTIVE")
        else {
            return Ok(());
        };
        let dest = policy["destinationBucketName"].as_str().unwrap_or_default();
        let (_, _, dest) = self.bucket(ctx, input, Some(dest)).await?;
        self.objects.replicate(ctx, bucket, &dest, name);
        Ok(())
    }

    /// Replicates what object operation `op` changed.
    async fn replicated(
        &self,
        ctx: &RequestContext,
        op: &str,
        bucket: &objects::Bucket,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let body = |f: &str| input.body[f].as_str().unwrap_or_default();
        let names = match op {
            "PutObject" | "DeleteObject" | "CommitMultipartUpload" => {
                vec![input.param("objectName").unwrap_or_default()]
            }
            "RenameObject" => vec![body("sourceName"), body("newName")],
            _ => return Ok(()),
        };
        for name in names {
            self.replicate(ctx, bucket, input, name).await?;
        }
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameter")
}

fn valid_name(name: &str) -> Result<(), CloudError> {
    let ok = (1..=256).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    ok.then_some(()).ok_or_else(|| {
        invalid(format!("'{name}' is not a valid bucket name.")).with_code("InvalidBucketName")
    })
}

/// Refuses settings MCLE does not carry out.
fn supported_options(body: &Value) -> Result<(), CloudError> {
    for (field, only) in [
        ("publicAccessType", "NoPublicAccess"),
        ("autoTiering", "Disabled"),
    ] {
        if body[field].as_str().is_some_and(|v| v != only) {
            return Err(invalid(format!("MCLE supports only {field} {only}.")));
        }
    }
    if body["storageTier"]
        .as_str()
        .is_some_and(|t| !matches!(t, "Standard" | "Archive"))
    {
        return Err(invalid("A bucket's storageTier is Standard or Archive."));
    }
    Ok(())
}

/// `limit` and `page` over the whole list, as `opc-next-page` continues it.
fn page(mut out: OpOutput, input: &OpInput) -> Result<OpOutput, CloudError> {
    let number = |name: &str| match input.query(name) {
        None => Ok(None),
        Some(v) => v
            .parse::<usize>()
            .map(Some)
            .map_err(|_| invalid(format!("Invalid {name}: {v}"))),
    };
    let (limit, skip) = (number("limit")?, number("page")?.unwrap_or(0));
    if limit == Some(0) {
        return Err(invalid("limit must be at least 1"));
    }
    let Body::Json(Value::Array(items)) = &mut out.body else {
        return Ok(out);
    };
    let total = items.len();
    *items = std::mem::take(items)
        .into_iter()
        .skip(skip)
        .take(limit.unwrap_or(usize::MAX))
        .collect();
    let end = skip.saturating_add(items.len());
    if limit.is_some() && end < total {
        out = out.with_header("opc-next-page", end.to_string());
    }
    Ok(out)
}
