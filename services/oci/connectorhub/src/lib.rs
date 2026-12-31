#![forbid(unsafe_code)]
//! OCI Connector Hub: service connectors that move stream messages to functions,
//! notification topics, buckets and other streams.

#[path = "../gen/mod.rs"]
pub mod gen;

mod gzip;
mod moving;

use mcle_cloud_oci::ocid::{self, Kind, Ocids, WORK_REQUEST};
use mcle_engine_crud::CrudEngine;
use mcle_engine_log::LogEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest, Store,
};
use moving::Route;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, Weak};

static CONNECTOR: Kind = Kind::new(
    "ServiceConnector",
    "ServiceConnectors",
    "serviceConnectorId",
    "serviceconnector",
    "ACTIVE",
)
.with_tombstone("DELETED");

/// The members of a connector that a request sets.
const SETTINGS: [&str; 7] = [
    "displayName",
    "description",
    "source",
    "target",
    "tasks",
    "freeformTags",
    "definedTags",
];

pub struct ConnectorHub {
    ocids: Ocids,
    crud: CrudEngine,
    host: Host,
    logs: LogEngine,
    routes: Store<Route>,
    /// Serializes changes to connectors and their routes.
    lock: Mutex<()>,
    /// Sandboxes whose mover is running.
    running: Mutex<HashSet<String>>,
    me: Weak<ConnectorHub>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new_cyclic(|me| ConnectorHub {
        ocids: Ocids::new(host),
        crud: CrudEngine::new(host),
        host: host.clone(),
        logs: LogEngine::new(host),
        routes: Store::new(host.state.clone(), "oci-connector-routes"),
        lock: Mutex::new(()),
        running: Mutex::new(HashSet::new()),
        me: me.clone(),
    })))
}

struct Service(Arc<ConnectorHub>);

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn accepted(work_request: String) -> OpOutput {
    OpOutput::empty(202).with_header(WORK_REQUEST, work_request)
}

impl ConnectorHub {
    fn record(&self, sb: &SandboxId, id: &str, kind: &str) -> Result<Value, CloudError> {
        self.crud
            .list_all_with_id_prefix(sb, id)
            .into_iter()
            .find(|r| r.id == id && id.starts_with(&format!("ocid1.{kind}.")))
            .map(|r| r.body)
            .filter(|b| b["lifecycleState"] != "DELETED")
            .ok_or_else(|| ocid::not_found(kind, id))
    }

    fn check_source(&self, sb: &SandboxId, source: &Value) -> Result<(), CloudError> {
        if text(source, "kind") != "streaming" {
            return Err(ocid::invalid(format!(
                "MCLE moves data from Streaming sources only, not {:?}",
                text(source, "kind")
            )));
        }
        let cursor = text(&source["cursor"], "kind");
        if !["LATEST", "TRIM_HORIZON"].contains(&cursor) {
            return Err(ocid::invalid(
                "source.cursor.kind must be LATEST or TRIM_HORIZON",
            ));
        }
        self.record(sb, text(source, "streamId"), "stream")?;
        Ok(())
    }

    /// Checks `target` and fills in the namespace of a bucket.
    fn check_target(
        &self,
        sb: &SandboxId,
        source: &Value,
        target: &mut Value,
    ) -> Result<(), CloudError> {
        match text(target, "kind") {
            "functions" => {
                self.record(sb, text(target, "functionId"), "fnfunc")?;
            }
            "notifications" => {
                self.record(sb, text(target, "topicId"), "onstopic")?;
            }
            "streaming" => {
                let id = text(target, "streamId");
                self.record(sb, id, "stream")?;
                if id == text(source, "streamId") {
                    return Err(ocid::invalid(
                        "The source and target streams must be different",
                    ));
                }
            }
            "objectStorage" => {
                let bucket = text(target, "bucketName").to_string();
                let namespace = match text(target, "namespace") {
                    "" => mcle_cloud_oci::DEFAULT_NAMESPACE,
                    n => n,
                }
                .to_string();
                let found = self
                    .crud
                    .list(sb, "bucket", "")
                    .into_iter()
                    .any(|r| r.name == bucket && r.body["namespace"] == namespace.as_str());
                if !found {
                    return Err(ocid::not_found("Bucket", &bucket));
                }
                target["namespace"] = json!(namespace);
            }
            other => {
                return Err(ocid::invalid(format!(
                    "MCLE does not support {other:?} targets"
                )))
            }
        }
        Ok(())
    }

    fn check_tasks(tasks: &Value) -> Result<(), CloudError> {
        if tasks.as_array().is_some_and(|t| !t.is_empty()) {
            return Err(ocid::invalid("MCLE does not support connector tasks"));
        }
        Ok(())
    }

    /// Writes the route of an active or inactive connector. `rewind` starts the source over
    /// from its cursor.
    fn route(
        &self,
        ctx: &RequestContext,
        connector: &Value,
        rewind: bool,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let id = text(connector, "id");
        let source = &connector["source"];
        let stream = text(source, "streamId").to_string();
        let old = self.routes.get(sb, id).filter(|_| !rewind);
        let route = Route {
            active: connector["lifecycleState"] == "ACTIVE",
            positions: match &old {
                Some(r) => r.positions.clone(),
                None if source["cursor"]["kind"] == "LATEST" => self.ends(sb, &stream),
                None => BTreeMap::new(),
            },
            batches: old.map_or(0, |r| r.batches),
            stream,
            target: connector["target"].clone(),
            scope: ctx.scope.clone(),
            base_url: ctx.public_base_url.clone(),
        };
        self.routes.put(sb, id, &route)
    }

    fn create(&self, ctx: &RequestContext, body: &Value) -> Result<OpOutput, CloudError> {
        for k in ["displayName", "compartmentId"] {
            if text(body, k).is_empty() {
                return Err(ocid::invalid(format!("{k} is required")));
            }
        }
        let mut record = Map::new();
        record.insert("compartmentId".into(), body["compartmentId"].clone());
        for k in SETTINGS {
            if !body[k].is_null() {
                record.insert(k.into(), body[k].clone());
            }
        }
        record.insert("lifecycleState".into(), json!("ACTIVE"));
        record.insert("timeUpdated".into(), json!(self.ocids.now()));
        Self::check_tasks(&body["tasks"])?;
        self.check_source(&ctx.sandbox, &body["source"])?;
        let mut target = body["target"].clone();
        self.check_target(&ctx.sandbox, &body["source"], &mut target)?;
        record.insert("target".into(), target);
        let created = {
            let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            let created = self.ocids.create(ctx, &CONNECTOR, record)?;
            self.route(ctx, &created, true)?;
            created
        };
        self.start(&ctx.sandbox);
        let work = self
            .ocids
            .work_request(ctx, &CONNECTOR, "CREATED", &created)?;
        Ok(accepted(work))
    }

    /// Applies `change` to a live connector and its route under the lock.
    fn modify(
        &self,
        ctx: &RequestContext,
        id: &str,
        change: impl FnOnce(&mut Value) -> Result<bool, CloudError>,
    ) -> Result<OpOutput, CloudError> {
        let patched = {
            let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            let record = self
                .ocids
                .record(ctx, &CONNECTOR, id)
                .filter(|r| r.body["lifecycleState"] != "DELETED")
                .ok_or_else(|| ocid::not_found(CONNECTOR.noun, id))?;
            let mut body = record.body.clone();
            let rewind = change(&mut body)?;
            body["timeUpdated"] = json!(self.ocids.now());
            let patched = self.ocids.put(ctx, record, body)?;
            self.route(ctx, &patched, rewind)?;
            patched
        };
        self.start(&ctx.sandbox);
        let work = self
            .ocids
            .work_request(ctx, &CONNECTOR, "UPDATED", &patched)?;
        Ok(accepted(work))
    }

    fn set_state(
        &self,
        ctx: &RequestContext,
        id: &str,
        state: &str,
    ) -> Result<OpOutput, CloudError> {
        self.modify(ctx, id, |r| {
            if r["lifecycleState"] == state {
                return Err(ocid::conflict(format!("The connector is already {state}")));
            }
            r["lifecycleState"] = json!(state);
            Ok(false)
        })
    }

    fn update(&self, ctx: &RequestContext, id: &str, body: &Value) -> Result<OpOutput, CloudError> {
        Self::check_tasks(&body["tasks"])?;
        self.modify(ctx, id, |r| {
            let mut rewind = false;
            if !body["source"].is_null() {
                self.check_source(&ctx.sandbox, &body["source"])?;
                rewind = body["source"] != r["source"];
            }
            for k in SETTINGS {
                if !body[k].is_null() {
                    r[k] = body[k].clone();
                }
            }
            if !body["source"].is_null() || !body["target"].is_null() {
                let source = r["source"].clone();
                self.check_target(&ctx.sandbox, &source, &mut r["target"])?;
            }
            Ok(rewind)
        })
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param(CONNECTOR.param).unwrap_or_default();
        Ok(match op {
            "CreateServiceConnector" => self.create(ctx, &input.body)?,
            "GetServiceConnector" => ocid::one(self.ocids.get(ctx, &CONNECTOR, id)?),
            "ListServiceConnectors" => {
                let items: Vec<Value> = self
                    .ocids
                    .list(ctx, &CONNECTOR, input)
                    .into_iter()
                    .map(|mut v| {
                        if let Some(o) = v.as_object_mut() {
                            o.retain(|k, _| !["source", "target", "tasks"].contains(&k.as_str()));
                        }
                        v
                    })
                    .collect();
                OpOutput::json(json!({"items": items}))
            }
            "UpdateServiceConnector" => self.update(ctx, id, &input.body)?,
            "ActivateServiceConnector" => self.set_state(ctx, id, "ACTIVE")?,
            "DeactivateServiceConnector" => self.set_state(ctx, id, "INACTIVE")?,
            "ChangeServiceConnectorCompartment" => {
                let target = text(&input.body, "compartmentId");
                if target.is_empty() {
                    return Err(ocid::invalid("compartmentId is required"));
                }
                let moved = {
                    let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
                    self.ocids.change_compartment(ctx, &CONNECTOR, id, target)?;
                    self.ocids.get(ctx, &CONNECTOR, id)?
                };
                accepted(
                    self.ocids
                        .work_request(ctx, &CONNECTOR, "UPDATED", &moved)?,
                )
            }
            "DeleteServiceConnector" => {
                let gone = {
                    let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
                    let gone = self.ocids.get(ctx, &CONNECTOR, id)?;
                    self.ocids.delete(ctx, &CONNECTOR, id)?;
                    self.routes.delete(&ctx.sandbox, id);
                    gone
                };
                accepted(self.ocids.work_request(ctx, &CONNECTOR, "DELETED", &gone)?)
            }
            "ListWorkRequests" => OpOutput::json(
                json!({"items": self.ocids.work_requests(ctx, input.query("compartmentId"))}),
            ),
            "ListWorkRequestErrors" | "ListWorkRequestLogs" => {
                // The work request must exist.
                self.ocids
                    .serve_work_requests(ctx, "GetWorkRequest", input)
                    .transpose()?;
                OpOutput::json(json!({"items": []}))
            }
            _ => self
                .ocids
                .serve_work_requests(ctx, op, input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("connectorhub", op)))?,
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Service {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        for sb in sandboxes {
            self.0.start(sb);
        }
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
        // A connector kept across a restart resumes on the sandbox's next request.
        self.0.start(&ctx.sandbox);
        self.0.handle(ctx, meta.name, &input)
    }
}
