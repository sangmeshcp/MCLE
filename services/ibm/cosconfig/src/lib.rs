#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, Kind, Records};
use mcle_engine_object::{ListQuery, ObjectEngine};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Buckets the S3 API creates; this API reads and patches their configuration.
static BUCKET: Kind = Kind::new("cos.bucket", "Bucket");

const FIELDS: [&str; 4] = [
    "hard_quota",
    "firewall",
    "activity_tracking",
    "metrics_monitoring",
];

pub struct CosConfig {
    records: Records,
    objects: ObjectEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CosConfig {
        records: Records::new(host),
        objects: ObjectEngine::new(host),
    })
}

fn view(b: &Value) -> Value {
    let guid = b["_instance"].clone();
    let mut v = json!({
        "name": b["name"], "crn": b["crn"], "service_instance_id": guid,
        "service_instance_crn": b["_instance_crn"],
        "time_created": b["created"], "time_updated": b.get("config_updated").unwrap_or(&b["created"]),
    });
    for f in FIELDS {
        if let Some(x) = b.get(f) {
            v[f] = x.clone();
        }
    }
    v
}

fn etag(b: &Value) -> String {
    let t = b.get("config_updated").unwrap_or(&b["created"]);
    format!("\"{}\"", t.as_str().unwrap_or_default())
}

fn check(patch: &Value) -> Result<(), CloudError> {
    if patch
        .get("hard_quota")
        .is_some_and(|q| !q.is_null() && q.as_i64().is_none_or(|q| q < 0))
    {
        return Err(records::invalid(
            "hard_quota must be a non-negative integer",
        ));
    }
    if let Some(ips) = patch.pointer("/firewall/allowed_ip") {
        if !ips.is_null() && !ips.is_array() {
            return Err(records::invalid("firewall.allowed_ip must be a list"));
        }
    }
    for f in ["activity_tracking", "metrics_monitoring"] {
        let crn = patch.get(f).and_then(|x| {
            x.get("activity_tracker_crn")
                .or_else(|| x.get("metrics_monitoring_crn"))
        });
        if crn.is_some_and(|c| !c.as_str().is_some_and(|c| c.starts_with("crn:"))) {
            return Err(records::invalid(format!("{f} CRN must be a CRN")));
        }
    }
    Ok(())
}

impl CosConfig {
    /// The bucket's configuration with what its objects add up to.
    fn usage(&self, ctx: &RequestContext, name: &str, b: &Value) -> Value {
        let all = ListQuery {
            max: usize::MAX,
            ..ListQuery::default()
        };
        // The key the COS S3 API stores a bucket's objects under.
        let listed = self
            .objects
            .list_versions(&ctx.sandbox, &format!("ibm-cos/{name}"), &all);
        let (mut current, mut old, mut markers) = ((0u64, 0u64), (0u64, 0u64), 0u64);
        for item in listed.items {
            if item.version.delete_marker {
                markers += 1;
                continue;
            }
            let into = if item.latest { &mut current } else { &mut old };
            into.0 += 1;
            into.1 += item.version.size();
        }
        let mut v = view(b);
        v["object_count"] = json!(current.0);
        v["bytes_used"] = json!(current.1);
        v["noncurrent_object_count"] = json!(old.0);
        v["noncurrent_bytes_used"] = json!(old.1);
        v["delete_marker_count"] = json!(markers);
        v
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CosConfig {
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
        let name = input.param("bucket").unwrap_or_default().to_string();
        let b = self
            .records
            .find(ctx, &BUCKET, &name)
            .ok_or_else(|| not_found("Bucket", &name))?;
        match meta.name {
            "get_bucket_config" => {
                Ok(OpOutput::json(self.usage(ctx, &name, &b)).with_header("etag", etag(&b)))
            }
            "update_bucket_config" => {
                if let Some(m) = input.header("if-match") {
                    if m != "*" && m != etag(&b) {
                        return Err(records::conflict("The bucket configuration has changed")
                            .with_status(412));
                    }
                }
                check(&input.body)?;
                let now = self.records.now();
                self.records.modify(ctx, &BUCKET, &name, |b| {
                    for f in FIELDS {
                        match input.body.get(f) {
                            Some(Value::Null) => {
                                if let Some(m) = b.as_object_mut() {
                                    m.remove(f);
                                }
                            }
                            Some(Value::Object(p)) => {
                                let mut cur = b.get(f).cloned().unwrap_or_else(|| json!({}));
                                for (k, v) in p {
                                    cur[k.as_str()] = v.clone();
                                }
                                b[f] = cur;
                            }
                            Some(v) => b[f] = v.clone(),
                            None => {}
                        }
                    }
                    b["config_updated"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::empty(204))
            }
            op => Err(CloudError::not_implemented("cosconfig", op)),
        }
    }
}
