#![forbid(unsafe_code)]
//! Azure Firewall, firewall policies and rule collection groups as validated resources. No
//! traffic is filtered.

#[path = "../gen/mod.rs"]
pub mod gen;

mod rules;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants, merge, GENERIC_RESOURCE};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudRecord, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const FIREWALL: &str = "firewall";
const POLICY: &str = "policy";
const GROUP: &str = "rule_group";

fn invalid(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn missing(target: &str) -> CloudError {
    invalid(
        "InvalidResourceReference",
        format!("Resource {target} referenced by this request was not found."),
    )
}

fn default(target: &mut Value, value: Value) {
    if target.is_null() || target == "" {
        *target = value;
    }
}

fn same(a: &Value, b: &str) -> bool {
    a.as_str().is_some_and(|a| a.eq_ignore_ascii_case(b))
}

pub struct Firewall {
    generic: GenericCrudFacade,
    host: Host,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Firewall {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        lock: tokio::sync::Mutex::new(()),
    })
}

impl Firewall {
    fn record(&self, ctx: &RequestContext, kind: &str, id: &str) -> Option<CrudRecord> {
        self.generic
            .engine()
            .get(&ctx.sandbox, kind, &id.to_ascii_lowercase())
    }

    /// Every resource of `kind` in the sandbox: references cross subscriptions.
    fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<CrudRecord> {
        self.generic
            .engine()
            .list(&ctx.sandbox, kind, "/subscriptions/")
    }

    /// A subnet or address stored alone, or a subnet inline on its network.
    fn network_resource(&self, ctx: &RequestContext, id: &str) -> Option<Value> {
        let key = id.to_ascii_lowercase();
        if let Some(rec) = self.record(ctx, GENERIC_RESOURCE, &key) {
            return Some(rec.body);
        }
        let (network, name) = key.rsplit_once("/subnets/")?;
        self.record(ctx, GENERIC_RESOURCE, network)?.body["properties"]["subnets"]
            .as_array()?
            .iter()
            .find(|s| {
                s["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
            .cloned()
    }

    /// Who points at a policy, by the property that does.
    fn users(&self, ctx: &RequestContext, kind: &str, member: &str, policy: &str) -> Vec<Value> {
        self.all(ctx, kind)
            .iter()
            .filter(|r| same(&r.body["properties"][member]["id"], policy))
            .map(|r| json!({"id": r.body["id"]}))
            .collect()
    }

    /// The members of a policy that are worked out from other resources.
    fn decorate(&self, ctx: &RequestContext, body: &mut Value) {
        let Some(id) = body["id"].as_str().map(str::to_string) else {
            return;
        };
        let groups: Vec<Value> = self
            .generic
            .engine()
            .list(
                &ctx.sandbox,
                GROUP,
                &format!("{}/", id.to_ascii_lowercase()),
            )
            .iter()
            .map(|r| json!({"id": r.body["id"]}))
            .collect();
        body["properties"]["ruleCollectionGroups"] = Value::Array(groups);
        body["properties"]["firewalls"] =
            Value::Array(self.users(ctx, FIREWALL, "firewallPolicy", &id));
        body["properties"]["childPolicies"] =
            Value::Array(self.users(ctx, POLICY, "basePolicy", &id));
    }

    fn refuse_delete(&self, ctx: &RequestContext, id: &str) -> Result<(), CloudError> {
        let used = !self.users(ctx, FIREWALL, "firewallPolicy", id).is_empty()
            || !self.users(ctx, POLICY, "basePolicy", id).is_empty();
        if used {
            return Err(invalid(
                "InUseResourceCannotBeDeleted",
                "The firewall policy is used by a firewall or a child policy.",
            ));
        }
        Ok(())
    }

    fn settle(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        previous: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let rec = self
            .record(ctx, kind, id)
            .ok_or_else(|| CloudError::internal("the resource was not stored"))?;
        let mut body = rec.body.clone();
        let display = body["id"].as_str().unwrap_or(id).to_string();
        let etag = format!("W/\"{}\"", self.host.ids.uuid());
        body["etag"] = json!(etag);
        if !body["properties"].is_object() {
            body["properties"] = json!({});
        }
        body["properties"]["provisioningState"] = json!("Succeeded");
        match kind {
            FIREWALL => self.settle_firewall(ctx, previous, &display, &etag, &mut body),
            POLICY => {
                let p = &mut body["properties"];
                default(&mut p["sku"], json!({"tier": "Standard"}));
                default(&mut p["threatIntelMode"], json!("Alert"));
            }
            _ => {
                body["type"] = json!("Microsoft.Network/FirewallPolicies/RuleCollectionGroups");
            }
        }
        Ok(self.generic.engine().replace(&ctx.sandbox, rec, body)?.body)
    }

    fn settle_firewall(
        &self,
        ctx: &RequestContext,
        previous: Option<&Value>,
        id: &str,
        etag: &str,
        body: &mut Value,
    ) {
        let address = body["properties"]["ipConfigurations"][0]["properties"]["subnet"]["id"]
            .as_str()
            .and_then(|s| self.network_resource(ctx, s))
            .and_then(|s| rules::first_usable(&s["properties"]["addressPrefix"]));
        let p = &mut body["properties"];
        default(
            &mut p["sku"],
            json!({"name": "AZFW_VNet", "tier": "Standard"}),
        );
        default(&mut p["threatIntelMode"], json!("Alert"));
        for list in [
            "networkRuleCollections",
            "applicationRuleCollections",
            "natRuleCollections",
        ] {
            default(&mut p[list], json!([]));
        }
        for list in [
            "ipConfigurations",
            "networkRuleCollections",
            "applicationRuleCollections",
            "natRuleCollections",
        ] {
            for item in p[list].as_array_mut().into_iter().flatten() {
                if !item.is_object() {
                    continue;
                }
                let name = item["name"].as_str().unwrap_or_default().to_string();
                item["id"] = json!(format!("{id}/{list}/{name}"));
                item["etag"] = json!(etag);
                default(&mut item["properties"], json!({}));
                item["properties"]["provisioningState"] = json!("Succeeded");
            }
        }
        if let Some(first) = p["ipConfigurations"].get_mut(0) {
            let kept = previous.map(|v| {
                v["properties"]["ipConfigurations"][0]["properties"]["privateIPAddress"].clone()
            });
            if let Some(ip) = address.map(Value::from).or(kept).filter(|v| !v.is_null()) {
                first["properties"]["privateIPAddress"] = ip;
            }
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Firewall {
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
        let meta: &'static OpMeta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let Some(binding) = meta.crud else {
            return Err(CloudError::not_implemented("firewall", meta.name));
        };
        let kind = binding.resource;
        let id = arm_id(&input.path);
        let _guard = self.lock.lock().await;
        if kind == GROUP {
            let collection = match binding.verb {
                CrudVerb::List => id.as_str(),
                _ => id.rsplit_once('/').map(|(c, _)| c).unwrap_or_default(),
            };
            let owner = collection
                .rsplit_once('/')
                .map(|(p, _)| p)
                .unwrap_or_default();
            if self.record(ctx, POLICY, owner).is_none() {
                return Err(CloudError::not_found(format!(
                    "The parent resource '{owner}' could not be found."
                ))
                .with_code("ParentResourceNotFound"));
            }
        }
        let previous = match binding.verb {
            CrudVerb::List => None,
            _ => self.record(ctx, kind, &id).map(|r| r.body),
        };
        match binding.verb {
            CrudVerb::Upsert => self.validate(ctx, kind, &id, previous.as_ref(), &input.body)?,
            CrudVerb::Update => {
                // UpdateTags changes tags and nothing else.
                if let Some(old) = &previous {
                    let mut next = old.clone();
                    merge(&mut next, &input.body);
                    self.validate(ctx, kind, &id, previous.as_ref(), &next)?;
                }
            }
            CrudVerb::Delete => {
                if previous.is_none() {
                    return Ok(OpOutput::empty(204));
                }
                if kind == POLICY {
                    self.refuse_delete(ctx, &id)?;
                }
            }
            _ => {}
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match binding.verb {
            CrudVerb::Upsert | CrudVerb::Update => {
                let mut body = self.settle(ctx, kind, &id, previous.as_ref())?;
                if kind == POLICY {
                    self.decorate(ctx, &mut body);
                }
                out.body = Body::Json(body);
            }
            CrudVerb::Delete => delete_descendants(self.generic.engine(), &ctx.sandbox, &id),
            CrudVerb::Read if kind == POLICY => {
                if let Body::Json(body) = &mut out.body {
                    self.decorate(ctx, body);
                }
            }
            CrudVerb::List if kind == POLICY => {
                if let Body::Json(body) = &mut out.body {
                    for item in body["value"].as_array_mut().into_iter().flatten() {
                        self.decorate(ctx, item);
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
