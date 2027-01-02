#![forbid(unsafe_code)]
//! Cloud Build triggers as a control plane. No build is run.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::aip::{exists, invalid, not_found, Records};
use mcle_cloud_gcp::{lists, query, ts};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// What can start a trigger; exactly one is set.
const SOURCES: [&str; 8] = [
    "github",
    "triggerTemplate",
    "webhookConfig",
    "pubsubConfig",
    "repositoryEventConfig",
    "bitbucketServerTriggerConfig",
    "developerConnectEventConfig",
    "sourceToBuild",
];
/// Where the build to run is described; exactly one is set.
const BUILDS: [&str; 4] = ["build", "filename", "gitFileSource", "autodetect"];
const OUTPUT: [&str; 3] = ["id", "createTime", "resourceName"];

struct Triggers {
    records: Records,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Triggers {
        records: Records::new(
            host,
            "gcp-cloudbuild",
            "gcp-cloudbuild-operations",
            "google.devtools.cloudbuild.v1",
        ),
        host: host.clone(),
    })
}

fn set(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Bool(b) => *b,
        Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}

fn check(trigger: &Value) -> Result<(), CloudError> {
    let name = trigger["name"].as_str().unwrap_or_default();
    let named = (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !named {
        return Err(invalid(
            "name must be 1 to 64 letters, digits and hyphens, starting with a letter or digit",
        ));
    }
    // A repository to build from may go with an event that names none.
    let with_source = ["webhookConfig", "pubsubConfig"]
        .iter()
        .any(|k| set(&trigger[*k]));
    let sources = SOURCES
        .iter()
        .filter(|k| !(with_source && **k == "sourceToBuild"))
        .filter(|k| set(&trigger[**k]))
        .count();
    if sources != 1 {
        return Err(invalid(format!(
            "Exactly one of {} must be set.",
            SOURCES.join(", ")
        )));
    }
    if BUILDS.iter().filter(|k| set(&trigger[**k])).count() != 1 {
        return Err(invalid(format!(
            "Exactly one of {} must be set.",
            BUILDS.join(", ")
        )));
    }
    if set(&trigger["webhookConfig"]) && !set(&trigger["webhookConfig"]["secret"]) {
        return Err(invalid("webhookConfig.secret is required."));
    }
    if set(&trigger["pubsubConfig"]) && !set(&trigger["pubsubConfig"]["topic"]) {
        return Err(invalid("pubsubConfig.topic is required."));
    }
    Ok(())
}

impl Triggers {
    fn all(&self, ctx: &RequestContext, collection: &str) -> Vec<(String, Value)> {
        self.records.list(&ctx.sandbox, collection)
    }

    /// The stored name of the trigger of `collection` that has `key` as its id or name.
    fn find(
        &self,
        ctx: &RequestContext,
        collection: &str,
        key: &str,
    ) -> Result<(String, Value), CloudError> {
        let all = self.all(ctx, collection);
        all.iter()
            .find(|(_, t)| t["id"] == key)
            .or_else(|| all.iter().find(|(_, t)| t["name"] == key))
            .cloned()
            .ok_or_else(|| not_found(&format!("{collection}/{key}")))
    }

    fn unique(
        &self,
        ctx: &RequestContext,
        collection: &str,
        trigger: &Value,
    ) -> Result<(), CloudError> {
        let taken = self
            .all(ctx, collection)
            .iter()
            .any(|(_, t)| t["name"] == trigger["name"] && t["id"] != trigger["id"]);
        match taken {
            true => Err(exists(&format!(
                "{collection}/{}",
                trigger["name"].as_str().unwrap_or_default()
            ))),
            false => Ok(()),
        }
    }

    fn run(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<OpOutput, CloudError> {
        let param = |a: &str, b: &str| {
            input
                .param(a)
                .or_else(|| input.param(b))
                .unwrap_or_default()
                .to_string()
        };
        let location = input.param("locationsId").unwrap_or("global");
        let collection = format!(
            "projects/{}/locations/{location}/triggers",
            param("projectId", "projectsId")
        );
        let id = param("triggerId", "triggersId");
        let verb = op.rsplit('.').next().unwrap_or_default();
        let _guard = self.records.lock();
        let sb = &ctx.sandbox;
        match verb {
            "create" => {
                let mut trigger = input.body.clone();
                let Some(o) = trigger.as_object_mut() else {
                    return Err(invalid("A trigger is required."));
                };
                o.retain(|k, v| !v.is_null() && !OUTPUT.contains(&k.as_str()));
                let id = self.host.ids.uuid().to_string();
                if !set(&trigger["name"]) {
                    trigger["name"] = json!(format!("trigger-{}", &id[..8]));
                }
                trigger["id"] = json!(id);
                check(&trigger)?;
                self.unique(ctx, &collection, &trigger)?;
                let name = format!("{collection}/{id}");
                trigger["resourceName"] = json!(name);
                trigger["createTime"] = json!(ts(self.host.clock.now()));
                self.records.put(sb, &name, &trigger)?;
                Ok(OpOutput::json(trigger))
            }
            "get" => Ok(OpOutput::json(self.find(ctx, &collection, &id)?.1)),
            "list" => {
                let items = self
                    .all(ctx, &collection)
                    .into_iter()
                    .map(|(_, t)| t)
                    .collect();
                Ok(OpOutput::json(lists::page(input, "triggers", items)?))
            }
            "patch" => {
                let (name, held) = self.find(ctx, &collection, &id)?;
                let sent = input.body.as_object().cloned().unwrap_or_default();
                // Without a mask the body is the whole trigger.
                let mut next = match query(input, "updateMask").filter(|m| !m.is_empty()) {
                    Some(mask) => {
                        let mut next = held.clone();
                        for field in mask.split(',').map(str::trim) {
                            if OUTPUT.contains(&field) || field.contains('.') {
                                return Err(invalid(format!("Cannot update '{field}'.")));
                            }
                            next[field] = sent.get(field).cloned().unwrap_or_default();
                        }
                        next
                    }
                    None => Value::Object(sent),
                };
                if let Some(o) = next.as_object_mut() {
                    o.retain(|_, v| !v.is_null());
                }
                for field in OUTPUT {
                    next[field] = held[field].clone();
                }
                if !set(&next["name"]) {
                    next["name"] = held["name"].clone();
                }
                check(&next)?;
                self.unique(ctx, &collection, &next)?;
                self.records.put(sb, &name, &next)?;
                Ok(OpOutput::json(next))
            }
            "delete" => {
                let (name, _) = self.find(ctx, &collection, &id)?;
                self.records.remove(sb, &name);
                Ok(OpOutput::json(json!({})))
            }
            _ => Err(CloudError::not_implemented("cloudbuild", op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Triggers {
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
        self.run(ctx, meta.name, &input)
    }
}
