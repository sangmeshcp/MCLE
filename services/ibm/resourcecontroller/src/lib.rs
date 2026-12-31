#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::records::{self, crn_instance, Kind, Records};
use mcle_cloud_ibm::{catalog, databases, DEFAULT_RESOURCE_GROUP};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

static INSTANCE: Kind = records::RESOURCE_INSTANCE;
/// The CRUD-engine type instances were stored under before keys were supported.
const LEGACY: &str = "resource_instance";
static KEY: Kind = Kind::new("resource-key", "Resource key");

/// Resource instances and their keys. Deleted ones stay readable as `state: removed`, as
/// the real controller keeps them for reclamation; lists leave them out.
pub struct ResourceController {
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ResourceController {
        records: Records::new(host),
    })
}

fn op_state(kind: &str) -> Value {
    json!({"type": kind, "state": "succeeded", "async": false, "cancelable": false, "poll": false,
        "description": format!("Completed {kind} instance operation")})
}

/// Where an Event Streams instance's clients connect: MCLE's one Kafka listener, whose port
/// changes between runs, so it is read when asked for. `None` for any other service.
fn event_streams(host: &Host, inst: &Value) -> Option<Value> {
    if inst["resource_id"] != "messagehub" {
        return None;
    }
    let guid = inst["guid"].as_str().unwrap_or_default();
    let region = inst["region_id"].as_str().unwrap_or("us-south");
    let brokers: Vec<String> = mcle_wire_kafka::listening(host)
        .map(|l| l.address)
        .into_iter()
        .collect();
    let admin = format!("https://{guid}.svc01.{region}.eventstreams.cloud.ibm.com");
    Some(json!({"kafka_brokers_sasl": brokers, "kafka_http_url": admin}))
}

fn with_endpoints(host: &Host, mut inst: Value) -> Value {
    if let Some(e) = event_streams(host, &inst) {
        inst["extensions"] = e;
    }
    inst
}

fn live(v: &Value) -> bool {
    v["state"] != "removed"
}

fn locked(id: &str) -> CloudError {
    CloudError::new(
        mcle_sdk::error::ErrorKind::Conflict,
        format!("Resource instance {id} is locked."),
    )
    .with_code("resource_instance_locked")
}

impl ResourceController {
    /// Moves instances saved by earlier versions (generic CRUD records) into this store.
    fn migrate(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let engine = mcle_engine_crud::CrudEngine::new(self.records.host());
        for rec in engine.list(&ctx.sandbox, LEGACY, "") {
            let mut b = rec.body.clone();
            let plan = b["resource_plan_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            records::merge(
                &mut b,
                &json!({
                    "created_at": mcle_cloud_ibm::ts(rec.created),
                    "updated_at": mcle_cloud_ibm::ts(rec.updated),
                }),
            );
            for (k, v) in [
                (
                    "resource_id",
                    json!(catalog::plan(&plan).map_or(plan.as_str(), |p| p.0)),
                ),
                ("resource_group_crn", json!("")),
                ("extensions", json!({})),
                ("onetime_credentials", json!(false)),
                ("deleted_at", Value::Null),
            ] {
                if b.get(k).is_none() {
                    b[k] = v;
                }
            }
            if self.records.find(ctx, &INSTANCE, &rec.id).is_none() {
                self.records.put(ctx, &INSTANCE, &rec.id, &b)?;
            }
            engine.delete(&ctx.sandbox, LEGACY, &rec.id);
        }
        Ok(())
    }

    fn create_instance(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let name = input.body_str("name").unwrap_or_default();
        let plan = input.body_str("resource_plan_id").unwrap_or_default();
        if name.is_empty() || plan.is_empty() {
            return Err(records::invalid("name and resource_plan_id are required"));
        }
        let target = input.body_str("target").unwrap_or_default();
        let (service, location) = match catalog::deployment(target) {
            Some((s, l)) => (s.to_string(), l),
            None => (
                catalog::plan(plan).map_or_else(|| plan.to_string(), |p| p.0.to_string()),
                if target.is_empty() {
                    records::scope(ctx).2
                } else {
                    target.to_string()
                },
            ),
        };
        let (account, _, _) = records::scope(ctx);
        let rg = input
            .body_str("resource_group")
            .unwrap_or(DEFAULT_RESOURCE_GROUP);
        let guid = self.records.uuid();
        let crn = format!("crn:v1:bluemix:public:{service}:{location}:a/{account}:{guid}::");
        let now = self.records.now();
        let url = format!("/v2/resource_instances/{guid}");
        let body = json!({
            "id": crn, "guid": guid, "crn": crn, "url": url, "name": name,
            "region_id": location, "account_id": account,
            "resource_plan_id": plan, "resource_id": service,
            "resource_group_id": rg,
            "resource_group_crn": format!("crn:v1:bluemix:public:resource-controller::a/{account}::resource-group:{rg}"),
            "target_crn": target, "parameters": input.body.get("parameters").cloned().unwrap_or(json!({})),
            "allow_cleanup": input.body.get("allow_cleanup").cloned().unwrap_or(json!(false)),
            "state": "active", "type": "service_instance", "sub_type": null,
            "dashboard_url": format!("https://cloud.ibm.com/services/{service}/{}", crn.replace(':', "%3A").replace('/', "%2F")),
            "last_operation": op_state("create"),
            "resource_aliases_url": format!("{url}/resource_aliases"),
            "resource_bindings_url": format!("{url}/resource_bindings"),
            "resource_keys_url": format!("{url}/resource_keys"),
            "plan_history": [{"resource_plan_id": plan, "start_date": now}],
            "migrated": false, "extensions": catalog::extensions(&service, &location, &guid), "controlled_by": "", "locked": false,
            "onetime_credentials": false,
            "created_at": now, "updated_at": now, "deleted_at": null,
            "created_by": ctx.principal.id, "updated_by": ctx.principal.id, "deleted_by": "",
            "scheduled_reclaim_at": null, "scheduled_reclaim_by": "", "restored_at": null, "restored_by": "",
        });
        self.records.create(ctx, &INSTANCE, &guid, body)
    }

    fn create_key(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let name = input.body_str("name").unwrap_or_default();
        let source = input.body_str("source").unwrap_or_default();
        if name.is_empty() || source.is_empty() {
            return Err(records::invalid("name and source are required"));
        }
        let inst = self.records.get(ctx, &INSTANCE, crn_instance(source))?;
        if !live(&inst) {
            return Err(mcle_cloud_ibm::access::not_found(
                "Resource instance",
                source,
            ));
        }
        if inst["resource_id"] == "dashdb-for-transactions" {
            return Err(records::invalid(
                "MCLE runs no Db2 server, so it cannot issue credentials for this instance",
            ));
        }
        let guid = self.records.uuid();
        let icrn = inst["crn"].as_str().unwrap_or_default();
        let crn = format!("{}:resource-key:{guid}", icrn.trim_end_matches(':'));
        let role = input
            .body
            .get("role")
            .cloned()
            .unwrap_or(json!("crn:v1:bluemix:public:iam::::serviceRole:Writer"));
        let params = input.body.get("parameters").cloned().unwrap_or(json!({}));
        let apikey = format!("mcle{}", self.records.uuid().replace('-', ""));
        let mut creds = json!({
            "apikey": apikey,
            "iam_apikey_description": format!("Auto-generated for key {guid}"),
            "iam_apikey_name": name,
            "iam_role_crn": role,
            "iam_serviceid_crn": format!("crn:v1:bluemix:public:iam-identity::a/{}::serviceid:ServiceId-{guid}", inst["account_id"].as_str().unwrap_or_default()),
            "resource_instance_id": icrn,
        });
        if params["HMAC"] == true || params["HMAC"] == "true" {
            let raw = self.records.uuid().replace('-', "") + &self.records.uuid().replace('-', "");
            creds["cos_hmac_keys"] =
                json!({"access_key_id": &raw[..32], "secret_access_key": &raw[16..64]});
        }
        if let Some(Value::Object(at)) = event_streams(self.records.host(), &inst) {
            creds["kafka_admin_url"] = at["kafka_http_url"].clone();
            for (k, v) in at {
                creds[k] = v;
            }
            creds["user"] = json!("token");
            creds["password"] = creds["apikey"].clone();
        }
        let now = self.records.now();
        let body = json!({
            "id": crn, "guid": guid, "crn": crn, "url": format!("/v2/resource_keys/{guid}"), "name": name,
            "account_id": inst["account_id"], "resource_group_id": inst["resource_group_id"],
            "source_crn": icrn, "role": role, "state": "active", "credentials": creds,
            "iam_compatible": true, "migrated": false, "onetime_credentials": false,
            "resource_instance_url": inst["url"],
            "created_at": now, "updated_at": now, "deleted_at": null,
            "created_by": ctx.principal.id, "updated_by": ctx.principal.id, "deleted_by": "",
        });
        self.records.create(ctx, &KEY, &guid, body)
    }

    /// Adds the connection and a login of its own to a key of a database instance.
    async fn database_key(
        &self,
        ctx: &RequestContext,
        inst: &Value,
        key: Value,
    ) -> Result<Value, CloudError> {
        let Some(ep) = databases::ensure(self.records.host(), ctx, inst).await? else {
            return Ok(key);
        };
        let guid = key["guid"].as_str().unwrap_or_default().to_string();
        let user = format!("ibm_cloud_{}", guid.replace('-', "_"));
        let password = self.records.uuid().replace('-', "");
        let (user, password) =
            databases::login(self.records.host(), ctx, inst, &ep, &user, &password).await?;
        let mut conn = databases::connection(
            inst,
            &ep.host,
            ep.port,
            &user,
            Some(&password),
            true,
            ep.external.then_some(ep.database.as_str()),
        );
        let crn = inst["crn"].as_str().unwrap_or_default();
        let region = inst["region_id"].as_str().unwrap_or("us-south");
        let creds = conn.as_object_mut().map(std::mem::take).unwrap_or_default();
        self.records
            .modify(ctx, &KEY, &guid, move |b| {
                for (k, v) in creds {
                    b["credentials"]["connection"][k] = v;
                }
                b["credentials"]["instance_administration_api"] = json!({
                    "deployment_id": crn, "instance_id": crn,
                    "root": format!("https://api.{region}.databases.cloud.ibm.com/v5/ibm"),
                });
                Ok(())
            })
            .map(|(b, ())| b)
    }

    fn list(&self, ctx: &RequestContext, kind: &Kind, input: &OpInput) -> Value {
        let filters: Vec<(&str, &str)> = [
            "name",
            "guid",
            "resource_group_id",
            "resource_id",
            "resource_plan_id",
            "type",
            "state",
        ]
        .into_iter()
        .filter_map(|k| input.query(k).map(|v| (k, v)))
        .collect();
        let mut items: Vec<Value> = self
            .records
            .all(ctx, kind)
            .into_iter()
            .filter(|v| {
                (live(v) || input.query("state") == Some("removed"))
                    && filters.iter().all(|(k, f)| v[*k] == *f)
            })
            .collect();
        items.sort_by(|a, b| a["created_at"].as_str().cmp(&b["created_at"].as_str()));
        json!({"rows_count": items.len(), "next_url": null, "resources": items})
    }

    /// Marks a record removed; `404` when it already is.
    fn remove(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<(), CloudError> {
        let now = self.records.now();
        let who = ctx.principal.id.clone();
        self.records
            .modify(ctx, kind, id, |b| {
                if !live(b) {
                    return Err(mcle_cloud_ibm::access::not_found(kind.noun, id));
                }
                if b["locked"] == true {
                    return Err(locked(id));
                }
                b["state"] = json!("removed");
                b["deleted_at"] = json!(now);
                b["deleted_by"] = json!(who);
                if b.get("last_operation").is_some() {
                    b["last_operation"] = op_state("delete");
                }
                Ok(())
            })
            .map(|_| ())
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.migrate(ctx)?;
        let raw = input.param("id").unwrap_or_default();
        let iid = crn_instance(raw);
        let kid = raw.rsplit(':').next().unwrap_or(raw);
        let set = |kind: &Kind, id: &str, patch: Value| self.records.patch(ctx, kind, id, &patch);
        Ok(match op {
            "create_resource_instance" => {
                let inst = self.create_instance(ctx, input)?;
                OpOutput::json_status(201, with_endpoints(self.records.host(), inst))
            }
            "list_resource_instances" => {
                let mut page = self.list(ctx, &INSTANCE, input);
                for inst in page["resources"].as_array_mut().into_iter().flatten() {
                    *inst = with_endpoints(self.records.host(), inst.take());
                }
                OpOutput::json(page)
            }
            "get_resource_instance" => {
                let inst = self.records.get(ctx, &INSTANCE, iid)?;
                OpOutput::json(with_endpoints(self.records.host(), inst))
            }
            "update_resource_instance" => {
                let cur = self.records.get(ctx, &INSTANCE, iid)?;
                if !live(&cur) {
                    return Err(mcle_cloud_ibm::access::not_found("Resource instance", raw));
                }
                let mut patch =
                    json!({"last_operation": op_state("update"), "updated_by": ctx.principal.id});
                for k in ["name", "parameters", "resource_plan_id", "allow_cleanup"] {
                    if let Some(v) = input.body.get(k) {
                        patch[k] = v.clone();
                    }
                }
                OpOutput::json(with_endpoints(
                    self.records.host(),
                    set(&INSTANCE, iid, patch)?,
                ))
            }
            "delete_resource_instance" => {
                self.remove(ctx, &INSTANCE, iid)?;
                for k in self.records.children(
                    ctx,
                    &KEY,
                    "source_crn",
                    self.records.get(ctx, &INSTANCE, iid)?["crn"]
                        .as_str()
                        .unwrap_or_default(),
                ) {
                    if live(&k) {
                        self.remove(ctx, &KEY, k["guid"].as_str().unwrap_or_default())?;
                    }
                }
                OpOutput::empty(202)
            }
            "lock_resource_instance" | "unlock_resource_instance" => {
                let lock = op == "lock_resource_instance";
                OpOutput::json(set(
                    &INSTANCE,
                    iid,
                    json!({"locked": lock, "last_operation": op_state(if lock { "lock" } else { "unlock" })}),
                )?)
            }
            "cancel_lastop_resource_instance" => {
                OpOutput::json(self.records.get(ctx, &INSTANCE, iid)?)
            }
            "list_resource_keys_for_instance" => {
                let inst = self.records.get(ctx, &INSTANCE, iid)?;
                let keys: Vec<Value> = self
                    .records
                    .children(
                        ctx,
                        &KEY,
                        "source_crn",
                        inst["crn"].as_str().unwrap_or_default(),
                    )
                    .into_iter()
                    .filter(live)
                    .collect();
                OpOutput::json(
                    json!({"rows_count": keys.len(), "next_url": null, "resources": keys}),
                )
            }
            "create_resource_key" => OpOutput::json_status(201, self.create_key(ctx, input)?),
            "list_resource_keys" => OpOutput::json(self.list(ctx, &KEY, input)),
            "get_resource_key" => OpOutput::json(self.records.get(ctx, &KEY, kid)?),
            "update_resource_key" => {
                let name = input.body.get("name").cloned().unwrap_or(Value::Null);
                OpOutput::json(set(
                    &KEY,
                    kid,
                    json!({"name": name, "updated_by": ctx.principal.id}),
                )?)
            }
            "delete_resource_key" => {
                self.remove(ctx, &KEY, kid)?;
                OpOutput::empty(204)
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, op)),
        })
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait::async_trait]
impl ServiceFacade for ResourceController {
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
        match meta.name {
            "create_resource_instance" => {
                let inst = {
                    let _turn = turn();
                    self.migrate(ctx)?;
                    self.create_instance(ctx, &input)?
                };
                if let Err(e) = databases::ensure(self.records.host(), ctx, &inst).await {
                    let _ = self.records.delete(
                        ctx,
                        &INSTANCE,
                        inst["guid"].as_str().unwrap_or_default(),
                    );
                    return Err(e);
                }
                Ok(OpOutput::json_status(201, inst))
            }
            "delete_resource_instance" => {
                let out = {
                    let _turn = turn();
                    self.handle(ctx, meta.name, &input)?
                };
                let id = crn_instance(input.param("id").unwrap_or_default());
                if let Some(inst) = self.records.find(ctx, &INSTANCE, id) {
                    databases::release(self.records.host(), ctx, &inst).await;
                }
                Ok(out)
            }
            "create_resource_key" => {
                let key = {
                    let _turn = turn();
                    self.migrate(ctx)?;
                    self.create_key(ctx, &input)?
                };
                let inst = self.records.get(
                    ctx,
                    &INSTANCE,
                    crn_instance(key["source_crn"].as_str().unwrap_or_default()),
                )?;
                Ok(OpOutput::json_status(
                    201,
                    self.database_key(ctx, &inst, key).await?,
                ))
            }
            name => {
                let _turn = turn();
                self.handle(ctx, name, &input)
            }
        }
    }
}
