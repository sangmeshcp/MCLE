#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_cloud_ibm::DEFAULT_RESOURCE_GROUP;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static GROUP: Kind = Kind::new("resource-group", "Resource group");
const QUOTA: &str = "7ce89f4a4c9a4cfd9d4b2c4b7c9e5f10";

/// Resource groups. Every account has the `Default` group, which cannot be deleted.
pub struct ResourceManager {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ResourceManager {
        records: Records::new(host),
    })
}

fn quota() -> Value {
    json!({"id": QUOTA, "name": "Trial Quota", "type": "trial", "number_of_apps": 4,
        "number_of_service_instances": 25, "default_number_of_instances_per_lite_plan": 1,
        "instances_per_app": 5, "instance_memory": "1G", "total_app_memory": "4G", "vsi_limit": 25,
        "resource_quotas": [], "created_at": "2020-01-01T00:00:00Z", "updated_at": "2020-01-01T00:00:00Z"})
}

impl ResourceManager {
    fn group(&self, ctx: &RequestContext, id: &str, name: &str, default: bool) -> Value {
        let (account, _, _) = records::scope(ctx);
        let now = self.records.now();
        json!({
            "id": id,
            "crn": format!("crn:v1:bluemix:public:resource-controller::a/{account}::resource-group:{id}"),
            "account_id": account,
            "name": name,
            "state": "ACTIVE",
            "default": default,
            "enable_reclamation": false,
            "quota_id": QUOTA,
            "quota_url": format!("/v2/quota_definitions/{QUOTA}"),
            "payment_methods_url": format!("/v2/resource_groups/{id}/payment_methods"),
            "resource_linkages": [],
            "teams_url": format!("/v2/resource_groups/{id}/teams"),
            "created_at": now,
            "updated_at": now,
        })
    }

    fn all(&self, ctx: &RequestContext) -> Vec<Value> {
        let mut v = vec![self.group(ctx, DEFAULT_RESOURCE_GROUP, "Default", true)];
        v.extend(self.records.all(ctx, &GROUP));
        v
    }

    fn get(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        if id == DEFAULT_RESOURCE_GROUP {
            return Ok(self.group(ctx, id, "Default", true));
        }
        self.records.get(ctx, &GROUP, id)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("id").unwrap_or_default();
        Ok(match op {
            "create_resource_group" => {
                let name = input.body_str("name").unwrap_or_default();
                if name.is_empty() {
                    return Err(records::invalid("name is required"));
                }
                if self.all(ctx).iter().any(|g| g["name"] == name) {
                    return Err(conflict(format!("Resource group {name} already exists.")));
                }
                let id = self.records.uuid().replace('-', "");
                let g = self.group(ctx, &id, name, false);
                self.records.create(ctx, &GROUP, &id, g.clone())?;
                OpOutput::json_status(201, json!({"id": g["id"], "crn": g["crn"]}))
            }
            "list_resource_groups" => {
                let name = input.query("name");
                let default = input.query("default").map(|d| d == "true");
                let groups: Vec<Value> = self
                    .all(ctx)
                    .into_iter()
                    .filter(|g| name.is_none_or(|n| g["name"] == n))
                    .filter(|g| default.is_none_or(|d| g["default"] == d))
                    .collect();
                OpOutput::json(json!({ "resources": groups }))
            }
            "get_resource_group" => OpOutput::json(self.get(ctx, id)?),
            "update_resource_group" => {
                if id == DEFAULT_RESOURCE_GROUP {
                    return Err(records::invalid(
                        "The default resource group cannot be renamed.",
                    ));
                }
                let patch =
                    json!({"name": input.body.get("name"), "state": input.body.get("state")});
                OpOutput::json(self.records.patch(ctx, &GROUP, id, &patch)?)
            }
            "delete_resource_group" => {
                if id == DEFAULT_RESOURCE_GROUP {
                    return Err(records::invalid(
                        "The default resource group cannot be deleted.",
                    ));
                }
                self.records.delete(ctx, &GROUP, id)?;
                OpOutput::empty(204)
            }
            "list_quota_definitions" => OpOutput::json(json!({ "resources": [quota()] })),
            "get_quota_definition" if id == QUOTA => OpOutput::json(quota()),
            "get_quota_definition" => {
                return Err(mcle_cloud_ibm::access::not_found("Quota definition", id))
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ResourceManager {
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
        self.handle(ctx, meta.name, &input)
    }
}
