#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, arm_type, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const ACCOUNT: &str = "account";
const ROTATION: &str = "key_rotation";
const THROUGHPUT: &str = "throughput";
/// Resources that can hold provisioned throughput.
const PROVISIONED: [&str; 9] = [
    "sql_database",
    "sql_container",
    "mongo_database",
    "mongo_collection",
    "gremlin_database",
    "gremlin_graph",
    "cassandra_keyspace",
    "cassandra_table",
    "table",
];
const KINDS: [&str; 4] = [
    "primary",
    "secondary",
    "primaryReadonly",
    "secondaryReadonly",
];

/// Generic ARM CRUD for Cosmos DB accounts and the resources of each API. An account gets
/// its endpoints and regional locations, a globally unique name, and regenerable keys.
pub struct CosmosDb {
    generic: GenericCrudFacade,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CosmosDb {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
    })
}

fn endpoint(name: &str) -> String {
    format!("https://{name}.documents.azure.com:443/")
}

/// Fill in each region's id and endpoint, and the read/write/failover views of them.
fn regions(name: &str, body: &mut Value) {
    let home = body["location"].as_str().unwrap_or("eastus").to_string();
    let mut locs = body["properties"]["locations"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if locs.is_empty() {
        locs.push(json!({"locationName": home, "failoverPriority": 0}));
    }
    for l in &mut locs {
        let region = l["locationName"]
            .as_str()
            .unwrap_or(&home)
            .to_ascii_lowercase()
            .replace(' ', "");
        l["locationName"] = json!(region);
        l["id"] = json!(format!("{name}-{region}"));
        l["documentEndpoint"] = json!(format!("https://{name}-{region}.documents.azure.com:443/"));
        l["provisioningState"] = json!("Succeeded");
        if l["isZoneRedundant"].is_null() {
            l["isZoneRedundant"] = json!(false);
        }
        if l["failoverPriority"].is_null() {
            l["failoverPriority"] = json!(0);
        }
    }
    locs.sort_by_key(|l| l["failoverPriority"].as_i64().unwrap_or_default());
    let p = &mut body["properties"];
    p["documentEndpoint"] = json!(endpoint(name));
    p["writeLocations"] = json!(locs[..1]);
    p["readLocations"] = json!(locs);
    p["failoverPolicies"] = json!(locs
        .iter()
        .map(|l| json!({"id": l["id"], "locationName": l["locationName"], "failoverPriority": l["failoverPriority"]}))
        .collect::<Vec<_>>());
    p["locations"] = json!(locs);
}

/// A database's or container's `resource` echoes its id with the system properties.
fn system_properties(body: &mut Value, name: &str) {
    let r = &mut body["properties"]["resource"];
    if !r.is_object() {
        *r = json!({});
    }
    r["id"] = json!(name);
    r["_rid"] = json!(key(name, 9).chars().take(8).collect::<String>());
    r["_ts"] = json!(0);
    r["_etag"] = json!(format!(
        "\"{}\"",
        key(name, 8).chars().take(16).collect::<String>()
    ));
}

/// The requested throughput, as `throughput` or `autoscaleSettings.maxThroughput`.
fn requested(options: &Value) -> Result<Option<Value>, CloudError> {
    let invalid = |m: &str| CloudError::invalid(m.to_string()).with_code("BadRequest");
    let manual = options["throughput"].as_u64();
    let max = options["autoscaleSettings"]["maxThroughput"].as_u64();
    Ok(match (manual, max) {
        (Some(_), Some(_)) => {
            return Err(invalid(
                "Set either throughput or autoscaleSettings, not both.",
            ))
        }
        (Some(n), None) if n >= 400 && n % 100 == 0 => Some(throughput(n, None)),
        (Some(_), None) => {
            return Err(invalid(
                "The offer throughput must be at least 400 RU/s, in steps of 100.",
            ))
        }
        (None, Some(n)) if n >= 1000 && n % 1000 == 0 => Some(throughput(n / 10, Some(n))),
        (None, Some(_)) => {
            return Err(invalid(
                "The autoscale maximum must be at least 1000 RU/s, in steps of 1000.",
            ))
        }
        (None, None) => None,
    })
}

fn throughput(current: u64, max: Option<u64>) -> Value {
    let mut r =
        json!({"throughput": current, "minimumThroughput": "400", "offerReplacePending": "false"});
    if let Some(max) = max {
        r["autoscaleSettings"] = json!({"maxThroughput": max});
    }
    r
}

impl CosmosDb {
    fn store_throughput(
        &self,
        ctx: &RequestContext,
        owner: &str,
        resource: Value,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let path = format!("{owner}/throughputSettings/default");
        let id = path.to_ascii_lowercase();
        let kind = arm_type(&path);
        let body = json!({"id": path, "name": "default", "type": kind,
            "properties": {"resource": resource}});
        match engine.get(sb, THROUGHPUT, &id) {
            Some(rec) => Ok(engine.replace(sb, rec, body)?.body),
            None => {
                let target = CrudTarget {
                    id,
                    name: "default".into(),
                    parent: format!("{}/", owner.to_ascii_lowercase()),
                };
                engine
                    .create(sb, THROUGHPUT, &target, body)?
                    .map(|r| r.body)
                    .ok_or_else(|| CloudError::internal("throughput was created twice"))
            }
        }
    }

    /// Get, update and migrate of `{resource}/throughputSettings/default`.
    fn throughput_op(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (owner, _) = id
            .to_ascii_lowercase()
            .find("/throughputsettings/")
            .map(|i| id.split_at(i))
            .unwrap_or((id, ""));
        let engine = self.generic.engine();
        let lower = owner.to_ascii_lowercase();
        let missing = || {
            CloudError::not_found("The requested resource or its throughput was not found.")
                .with_code("NotFound")
        };
        if !PROVISIONED
            .iter()
            .any(|kind| engine.get(&ctx.sandbox, kind, &lower).is_some())
        {
            return Err(missing());
        }
        let current = engine
            .get(
                &ctx.sandbox,
                THROUGHPUT,
                &format!("{lower}/throughputsettings/default"),
            )
            .ok_or_else(missing)?
            .body;
        if name.contains("_Get") {
            return Ok(OpOutput::json(current));
        }
        let now = &current["properties"]["resource"];
        let max = now["autoscaleSettings"]["maxThroughput"].as_u64();
        let next = if name.ends_with("ToAutoscale") {
            let manual = now["throughput"].as_u64().unwrap_or(400);
            let max = max.unwrap_or_else(|| manual.div_ceil(1000).max(1) * 1000);
            throughput(max / 10, Some(max))
        } else if name.ends_with("ToManualThroughput") {
            throughput(
                max.unwrap_or(now["throughput"].as_u64().unwrap_or(400)),
                None,
            )
        } else {
            requested(&input.body["properties"]["resource"])?.ok_or_else(|| {
                CloudError::invalid("No throughput was given.").with_code("BadRequest")
            })?
        };
        Ok(OpOutput::json(self.store_throughput(ctx, owner, next)?))
    }

    fn account(&self, ctx: &RequestContext, id: &str) -> Result<(), CloudError> {
        match self
            .generic
            .engine()
            .get(&ctx.sandbox, ACCOUNT, &id.to_ascii_lowercase())
        {
            Some(_) => Ok(()),
            None => Err(CloudError::not_found(format!(
                "Database account '{}' was not found.",
                id.rsplit('/').next().unwrap_or_default()
            ))
            .with_code("NotFound")),
        }
    }

    fn rotations(&self, ctx: &RequestContext, acct: &str) -> Value {
        let id = format!("{}/keyrotation", acct.to_ascii_lowercase());
        self.generic
            .engine()
            .get(&ctx.sandbox, ROTATION, &id)
            .map(|r| r.body)
            .unwrap_or_else(|| json!({}))
    }

    fn keys(&self, ctx: &RequestContext, acct: &str) -> Value {
        let n = self.rotations(ctx, acct);
        let k = |kind: &str, slot: u8| {
            key(
                &format!(
                    "{}#{kind}#{}",
                    acct.to_ascii_lowercase(),
                    n[kind].as_u64().unwrap_or(0)
                ),
                slot,
            )
        };
        json!({
            "primaryMasterKey": k("primary", 1),
            "secondaryMasterKey": k("secondary", 2),
            "primaryReadonlyMasterKey": k("primaryReadonly", 3),
            "secondaryReadonlyMasterKey": k("secondaryReadonly", 4),
        })
    }

    fn regenerate(&self, ctx: &RequestContext, acct: &str, kind: &str) -> Result<(), CloudError> {
        if !KINDS.contains(&kind) {
            return Err(CloudError::invalid(format!("Invalid keyKind '{kind}'.")));
        }
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = format!("{}/keyrotation", acct.to_ascii_lowercase());
        let current = engine.get(sb, ROTATION, &id);
        let mut body = current
            .as_ref()
            .map(|r| r.body.clone())
            .unwrap_or_else(|| json!({}));
        body[kind] = json!(body[kind].as_u64().unwrap_or(0) + 1);
        match current {
            Some(rec) => {
                engine.replace(sb, rec, body)?;
            }
            None => {
                let t = CrudTarget {
                    id,
                    name: "keyrotation".into(),
                    parent: format!("{}/", acct.to_ascii_lowercase()),
                };
                engine.create(sb, ROTATION, &t, body)?;
            }
        }
        Ok(())
    }

    fn custom(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if name == "DatabaseAccounts_CheckNameExists" {
            let wanted = id.rsplit('/').next().unwrap_or_default();
            let taken = !global_names::available(
                self.generic.engine(),
                &ctx.sandbox,
                "Microsoft.DocumentDB/databaseAccounts",
                wanted,
            );
            return Ok(OpOutput::empty(if taken { 200 } else { 404 }));
        }
        if name.contains("Throughput") || name.contains("Autoscale") {
            return self.throughput_op(ctx, name, id, input);
        }
        let acct = id.rsplit_once('/').map(|(a, _)| a).unwrap_or_default();
        self.account(ctx, acct)?;
        let keys = self.keys(ctx, acct);
        Ok(match name {
            "DatabaseAccounts_ListKeys" => OpOutput::json(keys),
            "DatabaseAccounts_ListReadOnlyKeys" | "DatabaseAccounts_GetReadOnlyKeys" => {
                OpOutput::json(json!({
                    "primaryReadonlyMasterKey": keys["primaryReadonlyMasterKey"],
                    "secondaryReadonlyMasterKey": keys["secondaryReadonlyMasterKey"],
                }))
            }
            "DatabaseAccounts_ListConnectionStrings" => {
                let ep = endpoint(acct.rsplit('/').next().unwrap_or_default());
                let cs = |field: &str, kind: &str, desc: &str| {
                    json!({"connectionString": format!("AccountEndpoint={ep};AccountKey={};", keys[field].as_str().unwrap_or_default()),
                        "description": desc, "keyKind": kind, "type": "Sql"})
                };
                OpOutput::json(json!({"connectionStrings": [
                    cs("primaryMasterKey", "Primary", "Primary SQL Connection String"),
                    cs("secondaryMasterKey", "Secondary", "Secondary SQL Connection String"),
                    cs("primaryReadonlyMasterKey", "PrimaryReadonly", "Primary Read-Only SQL Connection String"),
                    cs("secondaryReadonlyMasterKey", "SecondaryReadonly", "Secondary Read-Only SQL Connection String"),
                ]}))
            }
            "DatabaseAccounts_RegenerateKey" => {
                self.regenerate(
                    ctx,
                    acct,
                    input.body["keyKind"].as_str().unwrap_or_default(),
                )?;
                OpOutput::empty(200)
            }
            _ => return Err(CloudError::not_implemented("cosmosdb", name)),
        })
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for CosmosDb {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &id, &input);
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        // Throughput given with a new database or container becomes its offer.
        let offer = match binding.verb {
            CrudVerb::Upsert
                if PROVISIONED.contains(&binding.resource)
                    && engine
                        .get(sb, binding.resource, &id.to_ascii_lowercase())
                        .is_none() =>
            {
                requested(&input.body["properties"]["options"])?
            }
            _ => None,
        };
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            (ty, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(rec) = engine.get(sb, ty, &id.to_ascii_lowercase()) {
                    let name = id.rsplit('/').next().unwrap_or_default().to_string();
                    let mut body = rec.body.clone();
                    if ty == ACCOUNT {
                        regions(&name, &mut body);
                    } else {
                        system_properties(&mut body, &name);
                    }
                    if let Some(p) = body["properties"].as_object_mut() {
                        p.remove("options");
                    }
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                    if let Some(offer) = offer {
                        self.store_throughput(ctx, &id, offer)?;
                    }
                }
            }
            (_, CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_follow_failover_priority() {
        let mut b = json!({"location": "eastus", "properties": {"locations": [
            {"locationName": "West US", "failoverPriority": 1},
            {"locationName": "eastus", "failoverPriority": 0}]}});
        regions("acct", &mut b);
        let p = &b["properties"];
        assert_eq!(p["writeLocations"][0]["id"], "acct-eastus");
        assert_eq!(p["readLocations"][1]["locationName"], "westus");
        assert_eq!(p["failoverPolicies"][1]["failoverPriority"], 1);
        assert_eq!(
            p["documentEndpoint"],
            "https://acct.documents.azure.com:443/"
        );
    }
}
