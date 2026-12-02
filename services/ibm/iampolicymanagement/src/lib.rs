#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::{self, not_found};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct PolicyManagement {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(PolicyManagement { host: host.clone() })
}

impl PolicyManagement {
    fn build(
        &self,
        ctx: &RequestContext,
        id: &str,
        created: Option<&Value>,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let field = |k: &str| input.body.get(k).cloned().unwrap_or(json!([]));
        if field("subjects").as_array().is_none_or(Vec::is_empty)
            || field("roles").as_array().is_none_or(Vec::is_empty)
        {
            return Err(
                CloudError::invalid("subjects and roles are required").with_code("invalid_body")
            );
        }
        let roles: Vec<Value> = field("roles")
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let name = r["role_id"]
                    .as_str()
                    .unwrap_or_default()
                    .rsplit(':')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                json!({"role_id": r["role_id"], "display_name": name})
            })
            .collect();
        let now = access::now(&self.host);
        Ok(json!({
            "id": id,
            "type": input.body.get("type").cloned().unwrap_or(json!("access")),
            "description": input.body.get("description").cloned().unwrap_or(Value::Null),
            "subjects": field("subjects"),
            "roles": roles,
            "resources": field("resources"),
            "href": format!("{}/v1/policies/{id}", ctx.public_base_url),
            "created_at": created.and_then(|c| c.get("created_at")).cloned().unwrap_or(json!(now)),
            "created_by_id": created.and_then(|c| c.get("created_by_id")).cloned().unwrap_or(json!(ctx.principal.id)),
            "last_modified_at": now,
            "last_modified_by_id": ctx.principal.id,
            "state": "active",
        }))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for PolicyManagement {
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
        let (h, sb) = (&self.host, &ctx.sandbox);
        let id = input.param("policy_id").unwrap_or_default().to_string();
        let current = || access::get(h, sb, "policy", &id).ok_or_else(|| not_found("Policy", &id));
        Ok(match meta.name {
            "create_policy" => {
                let id = h.ids.uuid().to_string();
                let p = self.build(ctx, &id, None, &input)?;
                access::put(h, sb, "policy", &id, &p)?;
                OpOutput::json_status(201, p)
            }
            "list_policies" => {
                let account = input.query("account_id");
                let policies: Vec<Value> = access::all(h, sb, "policy")
                    .into_iter()
                    .filter(|p| {
                        account.is_none_or(|a| {
                            p["resources"].as_array().into_iter().flatten().any(|r| {
                                r["attributes"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .any(|x| x["name"] == "accountId" && x["value"] == a)
                            })
                        })
                    })
                    .collect();
                OpOutput::json(json!({ "policies": policies }))
            }
            "get_policy" => OpOutput::json(current()?).with_header("etag", "1"),
            "replace_policy" => {
                let old = current()?;
                let p = self.build(ctx, &id, Some(&old), &input)?;
                access::put(h, sb, "policy", &id, &p)?;
                OpOutput::json(p)
            }
            "delete_policy" => {
                current()?;
                access::delete(h, sb, "policy", &id);
                OpOutput::empty(204)
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
