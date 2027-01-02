#![forbid(unsafe_code)]
//! S3 Tables control plane: table buckets, namespaces and tables. No table data is held here.

#[path = "../gen/mod.rs"]
pub mod gen;

mod tables;

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use time::format_description::well_known::Rfc3339;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns| Store::new(host.state.clone(), ns);
    Arc::new(S3Tables {
        host: host.clone(),
        buckets: store("s3tables-buckets"),
        namespaces: store("s3tables-namespaces"),
        tables: store("s3tables-tables"),
        lock: Mutex::new(()),
    })
}

/// Buckets are keyed `{account}/{region}/{bucket}`, namespaces `.../{bucket}/{namespace}` and
/// tables `.../{bucket}/{namespace}/{table}`.
pub(crate) struct S3Tables {
    pub host: Host,
    pub buckets: Store<Value>,
    pub namespaces: Store<Value>,
    pub tables: Store<Value>,
    lock: Mutex<()>,
}

pub(crate) struct Place {
    pub sb: SandboxId,
    pub account: String,
    pub region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    pub fn key(&self, rest: &str) -> String {
        format!("{}/{}/{rest}", self.account, self.region)
    }

    pub fn arn(&self, bucket: &str) -> String {
        format!(
            "arn:aws:s3tables:{}:{}:bucket/{bucket}",
            self.region, self.account
        )
    }
}

#[async_trait::async_trait]
impl ServiceFacade for S3Tables {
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
        let place = Place::of(ctx);
        let p = &input;
        let out = match meta.name {
            "CreateTableBucket" => self.create_bucket(&place, p),
            "GetTableBucket" => self.get_bucket(&place, p),
            "ListTableBuckets" => self.list_buckets(&place, p),
            "DeleteTableBucket" => self.delete_bucket(&place, p),
            "GetTableBucketEncryption" => self.get_bucket_encryption(&place, p),
            "PutTableBucketEncryption" => self.put_bucket_encryption(&place, p),
            "DeleteTableBucketEncryption" => self.delete_bucket_encryption(&place, p),
            "GetTableBucketMaintenanceConfiguration" => self.get_bucket_maintenance(&place, p),
            "PutTableBucketMaintenanceConfiguration" => self.put_bucket_maintenance(&place, p),
            "CreateNamespace" => self.create_namespace(&place, p),
            "GetNamespace" => self.get_namespace(&place, p),
            "ListNamespaces" => self.list_namespaces(&place, p),
            "DeleteNamespace" => self.delete_namespace(&place, p),
            "CreateTable" => self.create_table(&place, p),
            "GetTable" => self.get_table(&place, p),
            "ListTables" => self.list_tables(&place, p),
            "RenameTable" => self.rename_table(&place, p),
            "DeleteTable" => self.delete_table(&place, p),
            "GetTableEncryption" => self.get_table_encryption(&place, p),
            "GetTableMetadataLocation" => self.get_metadata_location(&place, p),
            "UpdateTableMetadataLocation" => self.update_metadata_location(&place, p),
            "GetTableMaintenanceConfiguration" => self.get_table_maintenance(&place, p),
            "PutTableMaintenanceConfiguration" => self.put_table_maintenance(&place, p),
            "TagResource" => self.tag(&place, p),
            "UntagResource" => self.untag(&place, p),
            "ListTagsForResource" => self.list_tags(&place, p),
            name => Err(CloudError::not_implemented("s3tables", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}

pub(crate) fn bad(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequestException")
}

pub(crate) fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("NotFoundException")
}

pub(crate) fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message).with_code("ConflictException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A page of `items`, sorted by key, whose names start with the `prefix` asked for.
pub(crate) fn page(
    input: &OpInput,
    limit: &str,
    member: &str,
    items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match input.query(limit) {
        None => 1000,
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| bad(format!("{limit} must be from 1 to 1000")))?,
    };
    let after = input.query("continuationToken").unwrap_or_default();
    let prefix = input.query("prefix").unwrap_or_default();
    let mut rest = items.into_iter().filter(|(k, _)| {
        let name = k.rsplit('/').next().unwrap_or_default();
        k.as_str() > after && name.starts_with(prefix)
    });
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let mut body = json!({ member: out });
    if let (Some(_), Some(last)) = (rest.next(), last) {
        body["continuationToken"] = json!(last);
    }
    Ok(body)
}

/// The members `names` of a record that are present.
pub(crate) fn pick(record: &Value, names: &[&str]) -> Value {
    let mut out = json!({});
    for name in names {
        if !record[*name].is_null() {
            out[*name] = record[*name].clone();
        }
    }
    out
}

pub(crate) fn tags(given: &Value, mut old: Map<String, Value>) -> Result<Value, CloudError> {
    for (k, v) in given.as_object().into_iter().flatten() {
        if k.is_empty() || k.starts_with("aws:") || v.as_str().is_none_or(|v| v.len() > 256) {
            return Err(bad(format!("Invalid tag {k}")));
        }
        old.insert(k.clone(), v.clone());
    }
    if old.len() > 50 {
        return Err(bad("A resource can have at most 50 tags"));
    }
    Ok(Value::Object(old))
}

impl S3Tables {
    pub(crate) fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }
}
