#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod objects;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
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
        let object_op = [
            gen::op::PUT_OBJECT,
            gen::op::GET_OBJECT,
            gen::op::HEAD_OBJECT,
            gen::op::DELETE_OBJECT,
            gen::op::LIST_OBJECTS,
        ];
        if object_op.contains(&op) || op == gen::op::DELETE_BUCKET {
            self.generic
                .dispatch(ctx, gen::op::GET_BUCKET, input.clone())
                .await?;
        }
        match op {
            o if o == gen::op::PUT_OBJECT => self.objects.put(ctx, &input),
            o if o == gen::op::GET_OBJECT => self.objects.get(ctx, &input),
            o if o == gen::op::HEAD_OBJECT => self.objects.head(ctx, &input),
            o if o == gen::op::DELETE_OBJECT => self.objects.delete(ctx, &input),
            o if o == gen::op::LIST_OBJECTS => Ok(self.objects.list(ctx, &input)),
            o if o == gen::op::DELETE_BUCKET
                && !self
                    .objects
                    .in_bucket(ctx, input.param("bucketName").unwrap_or_default())
                    .is_empty() =>
            {
                Err(CloudError::new(
                    ErrorKind::Conflict,
                    "Bucket is not empty. Delete all objects before deleting this bucket.",
                )
                .with_code("BucketNotEmpty"))
            }
            _ => self.generic.dispatch(ctx, op, input).await,
        }
    }
}
