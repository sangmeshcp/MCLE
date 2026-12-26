#![forbid(unsafe_code)]

mod events;
#[path = "../gen/mod.rs"]
pub mod gen;
mod objects;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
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
    Arc::new(ObjectStorage {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        objects: objects::Objects::new(host),
    })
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
        if op == gen::op::LIST_RETENTION_RULES {
            self.generic
                .dispatch(ctx, gen::op::GET_BUCKET, input)
                .await?;
            return Ok(OpOutput::json(json!({"items": []})));
        }
        let name = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?
            .name;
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
        );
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
        if !object_op && !policy_op && !bucket_op {
            return self.generic.dispatch(ctx, op, input).await;
        }
        let found = self
            .generic
            .dispatch(ctx, gen::op::GET_BUCKET, input.clone())
            .await?;
        let record = match &found.body {
            Body::Json(v) => v.clone(),
            _ => Value::Null,
        };
        let bucket = objects::Bucket {
            namespace: input.param("namespaceName").unwrap_or_default().to_string(),
            name: input.param("bucketName").unwrap_or_default().to_string(),
            versioning: objects::Bucket::versioning(record["versioning"].as_str()),
            id: record["id"].as_str().unwrap_or_default().to_string(),
            compartment: record["compartmentId"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            events: record["objectEventsEnabled"] == true,
        };
        if object_op {
            return self.objects.serve(ctx, name, &bucket, &input);
        }
        if policy_op {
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
            return Err(CloudError::new(
                ErrorKind::Conflict,
                "The If-Match header does not match the bucket's etag.",
            )
            .with_code("NoEtagMatch")
            .with_status(412));
        }
        if op == gen::op::GET_BUCKET {
            let unchanged = input
                .header("if-none-match")
                .is_some_and(|m| m.trim_matches('"') == etag);
            if unchanged {
                return Ok(OpOutput::empty(304));
            }
            let mut record = record.clone();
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
            return self.generic.dispatch(ctx, op, input).await;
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
        Ok(out)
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

/// Refuses settings that would change how objects are read, which MCLE does not do.
fn supported_options(body: &Value) -> Result<(), CloudError> {
    for (field, only) in [
        ("publicAccessType", "NoPublicAccess"),
        ("storageTier", "Standard"),
        ("autoTiering", "Disabled"),
    ] {
        if body[field].as_str().is_some_and(|v| v != only) {
            return Err(invalid(format!("MCLE supports only {field} {only}.")));
        }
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
