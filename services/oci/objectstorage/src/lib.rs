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
        if !object_op && !policy_op && op != gen::op::DELETE_BUCKET {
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
