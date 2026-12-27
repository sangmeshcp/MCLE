#![forbid(unsafe_code)]
//! IBM Cloud Logs Routing: the targets platform logs are sent to. Nothing is routed.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::records::{self, Kind, Records};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static TARGET: Kind = Kind::new("logs_router.target", "Target");

pub struct LogsRouter {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(LogsRouter {
        records: Records::new(host),
    })
}

/// Names and regions: letters, digits, spaces and `- . _ :`, up to 1000.
fn valid_text(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 1000
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || " -._:".contains(c))
}

fn name(v: &Value) -> Result<&str, CloudError> {
    v.as_str()
        .filter(|s| valid_text(s))
        .ok_or_else(|| records::invalid("name has 1 to 1000 letters, digits, spaces and `-._:`"))
}

/// The destination of a target is an IBM Cloud Logs instance.
fn destination(v: &Value) -> Result<&str, CloudError> {
    v.as_str()
        .filter(|c| {
            c.len() <= 1000 && c.starts_with("crn:v1:") && c.split(':').nth(4) == Some("logs")
        })
        .ok_or_else(|| records::invalid("destination_crn must be the CRN of a Cloud Logs instance"))
}

impl LogsRouter {
    fn create(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let body = &input.body;
        let managed_by = body["managed_by"].as_str().unwrap_or("account");
        if !["account", "enterprise"].contains(&managed_by) {
            return Err(records::invalid("managed_by must be account or enterprise"));
        }
        let id = self.records.uuid();
        let now = self.records.now();
        let (account, _, region) = records::scope(ctx);
        let mut target = json!({
            "id": id,
            "name": name(&body["name"])?,
            "crn": format!("crn:v1:bluemix:public:logs-router:{region}:a/{account}::target:{id}"),
            "destination_crn": destination(&body["destination_crn"])?,
            "target_type": "cloud_logs",
            "write_status": {"status": "success"},
            "created_at": now,
            "updated_at": now,
        });
        // Both are answered only when the request set them.
        if let Some(region) = body["region"].as_str() {
            if !valid_text(region) {
                return Err(records::invalid("region is not a region name"));
            }
            target["region"] = json!(region);
        }
        if managed_by == "enterprise" {
            target["managed_by"] = json!(managed_by);
        }
        self.records.create(ctx, &TARGET, &id, target)
    }

    fn update(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let id = input.param("id").unwrap_or_default();
        let mut patch = json!({"updated_at": self.records.now()});
        if let Some(v) = input.body.get("name") {
            patch["name"] = json!(name(v)?);
        }
        if let Some(v) = input.body.get("destination_crn") {
            patch["destination_crn"] = json!(destination(v)?);
        }
        self.records.patch(ctx, &TARGET, id, &patch)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for LogsRouter {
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
        let id = input.param("id").unwrap_or_default();
        Ok(match meta.name {
            "list_targets" => OpOutput::json(json!({"targets": self.records.all(ctx, &TARGET)})),
            "create_target" => OpOutput::json_status(201, self.create(ctx, &input)?),
            "get_target" => OpOutput::json(self.records.get(ctx, &TARGET, id)?),
            "update_target" => OpOutput::json(self.update(ctx, &input)?),
            "delete_target" => {
                self.records.delete(ctx, &TARGET, id)?;
                OpOutput::empty(204)
            }
            other => return Err(CloudError::not_implemented("logs-router", other)),
        })
    }
}
