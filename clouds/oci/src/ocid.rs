//! OCID-addressed resources as most OCI APIs serve them: `CreateX` returns the resource with a
//! new OCID, `GetX`/`UpdateX`/`DeleteX` take it as a path parameter, `ListXs` filters by
//! compartment and query fields, and every resource carries a `lifecycleState`. Records live
//! in the shared CRUD store under `oci.<ocid type>`, keyed by OCID, parented by compartment.

use crate::{ts, DEFAULT_REGION};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudError, CrudRecord, CrudTarget, Host, OpInput, OpOutput, RequestContext, SandboxId, Scope,
};
use serde_json::{json, Map, Value};
use std::sync::Mutex;

/// Serializes read-modify-write of one record's body against parallel requests.
static WRITES: Mutex<()> = Mutex::new(());

/// One resource kind of an OCI API.
pub struct Kind {
    /// Operation noun: `CreateVcn` → `Vcn`.
    pub noun: &'static str,
    /// List noun: `ListVcns` → `Vcns`.
    pub plural: &'static str,
    /// Path parameter holding the OCID.
    pub param: &'static str,
    /// OCID type segment: `ocid1.vcn.…`.
    pub ocid: &'static str,
    /// State after create and update.
    pub ready: &'static str,
    /// `entityType` in work requests, when it is not the OCID type.
    pub entity: &'static str,
    /// State a deleted resource keeps, readable but unlisted; empty when delete removes it.
    pub tombstone: &'static str,
    /// Work-request operation types read noun first (`CLUSTER_CREATE`) instead of verb first.
    pub noun_first: bool,
}

impl Kind {
    pub const fn new(
        noun: &'static str,
        plural: &'static str,
        param: &'static str,
        ocid: &'static str,
        ready: &'static str,
    ) -> Self {
        Kind {
            noun,
            plural,
            param,
            ocid,
            ready,
            entity: "",
            tombstone: "",
            noun_first: false,
        }
    }

    pub const fn with_noun_first(self) -> Self {
        Kind {
            noun_first: true,
            ..self
        }
    }

    pub const fn with_tombstone(self, tombstone: &'static str) -> Self {
        Kind { tombstone, ..self }
    }

    pub const fn with_entity(self, entity: &'static str) -> Self {
        Kind { entity, ..self }
    }

    fn entity_type(&self) -> &'static str {
        if self.entity.is_empty() {
            self.ocid
        } else {
            self.entity
        }
    }
}

/// Query parameters that are paging or sorting, never field filters.
const NOT_FILTERS: [&str; 7] = [
    "compartmentId",
    "limit",
    "page",
    "sortBy",
    "sortOrder",
    "opcRequestId",
    "compartmentIdInSubtree",
];

pub fn not_found(what: &str, id: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!(
            "Either the {what} with id {id} does not exist or you are not authorized to access it."
        ),
    )
    .with_code("NotAuthorizedOrNotFound")
}

pub fn conflict(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg).with_code("Conflict")
}

pub fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("InvalidParameter")
}

fn store_type(ocid: &str) -> String {
    format!("oci.{ocid}")
}

/// Adds a kind's computed fields to a create body, or rejects it.
pub type Fill<'a> = dyn Fn(&Kind, &mut Map<String, Value>) -> Result<(), CloudError> + 'a;

/// Records and responses for OCID-addressed resources.
#[derive(Clone)]
pub struct Ocids {
    engine: CrudEngine,
    host: Host,
}

impl Ocids {
    pub fn new(host: &Host) -> Self {
        Self {
            engine: CrudEngine::new(host),
            host: host.clone(),
        }
    }

    pub fn region(ctx: &RequestContext) -> String {
        match &ctx.scope {
            Scope::Oci { region, .. } => region.clone(),
            _ => DEFAULT_REGION.into(),
        }
    }

    pub fn new_ocid(&self, ctx: &RequestContext, ty: &str) -> String {
        format!(
            "ocid1.{ty}.oc1.{}.{}",
            Self::region(ctx),
            self.host.ids.hex(60)
        )
    }

    pub fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    /// Stores `body` as a new `kind` resource with a fresh OCID and returns it.
    pub fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let id = match body.get("id").and_then(Value::as_str) {
            Some(id) => id.to_string(),
            None => self.new_ocid(ctx, kind.ocid),
        };
        body.insert("id".into(), json!(id));
        body.entry("lifecycleState")
            .or_insert_with(|| json!(kind.ready));
        body.entry("timeCreated")
            .or_insert_with(|| json!(self.now()));
        for k in ["freeformTags", "definedTags", "systemTags"] {
            body.entry(k).or_insert_with(|| json!({}));
        }
        let compartment = body
            .get("compartmentId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let t = CrudTarget {
            id: id.clone(),
            name: id.clone(),
            parent: compartment,
        };
        let body = Value::Object(body);
        self.engine
            .create(&ctx.sandbox, &store_type(kind.ocid), &t, body.clone())?
            .ok_or_else(|| conflict(format!("{} {id} already exists", kind.noun)))?;
        Ok(body)
    }

    pub fn record(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Option<CrudRecord> {
        self.engine.get(&ctx.sandbox, &store_type(kind.ocid), id)
    }

    /// Whether the resource is there and not deleted, for work that has no request.
    pub fn alive(&self, sandbox: &SandboxId, kind: &Kind, id: &str) -> bool {
        let found = self.engine.get(sandbox, &store_type(kind.ocid), id);
        found.is_some_and(|r| {
            kind.tombstone.is_empty() || r.body["lifecycleState"] != kind.tombstone
        })
    }

    pub fn get(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.record(ctx, kind, id)
            .map(|r| r.body)
            .ok_or_else(|| not_found(kind.noun, id))
    }

    /// Every `kind` resource, optionally limited to one compartment.
    pub fn all(&self, ctx: &RequestContext, kind: &Kind, compartment: Option<&str>) -> Vec<Value> {
        let mut recs: Vec<CrudRecord> = self
            .engine
            .list(
                &ctx.sandbox,
                &store_type(kind.ocid),
                compartment.unwrap_or(""),
            )
            .into_iter()
            .filter(|r| compartment.is_none_or(|c| r.parent == c))
            .filter(|r| kind.tombstone.is_empty() || r.body["lifecycleState"] != kind.tombstone)
            .collect();
        recs.sort_by_key(|r| r.created);
        recs.into_iter().map(|r| r.body).collect()
    }

    /// Every `kind` resource of a sandbox, for work that has no request scope.
    pub fn list_in(&self, sandbox: &SandboxId, kind: &Kind) -> Vec<Value> {
        let mut recs = self.engine.list(sandbox, &store_type(kind.ocid), "");
        recs.retain(|r| kind.tombstone.is_empty() || r.body["lifecycleState"] != kind.tombstone);
        recs.sort_by_key(|r| r.created);
        recs.into_iter().map(|r| r.body).collect()
    }

    /// `ListXs`: compartment plus any other query parameter that names a body field.
    pub fn list(&self, ctx: &RequestContext, kind: &Kind, input: &OpInput) -> Vec<Value> {
        let filters: Vec<(String, String)> = input
            .query
            .iter()
            .chain(&input.path_params)
            .filter(|(k, _)| !NOT_FILTERS.contains(&k.as_str()))
            .cloned()
            .collect();
        self.all(ctx, kind, input.query("compartmentId"))
            .into_iter()
            .filter(|v| {
                filters.iter().all(|(k, want)| match &v[k.as_str()] {
                    Value::String(s) => s == want,
                    Value::Bool(b) => b.to_string() == *want,
                    Value::Null => true,
                    _ => true,
                })
            })
            .collect()
    }

    /// Merges `patch` (top-level fields) into the stored resource.
    pub fn update(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        patch: &Value,
    ) -> Result<Value, CloudError> {
        self.engine
            .update::<CloudError>(&ctx.sandbox, &store_type(kind.ocid), id, |rec| {
                let mut body = rec.body.clone();
                if let (Some(b), Some(p)) = (body.as_object_mut(), patch.as_object()) {
                    for (k, v) in p {
                        if k != "id" && !v.is_null() {
                            b.insert(k.clone(), v.clone());
                        }
                    }
                }
                Ok(body)
            })?
            .map(|r| r.body)
            .ok_or_else(|| not_found(kind.noun, id))
    }

    /// Stores what `body` changes in `rec`, keeping what others wrote since it was read.
    pub fn put(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<Value, CloudError> {
        Ok(self.engine.rewrite(&ctx.sandbox, rec, body)?.body)
    }

    /// Applies `change` to a record's body under a lock, so parallel changes to the same
    /// record (rules on one security group, parts of one load balancer) are not lost.
    pub fn modify<T>(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        change: impl FnOnce(&mut Value) -> Result<T, CloudError>,
    ) -> Result<(Value, T), CloudError> {
        let _guard = WRITES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = self
            .record(ctx, kind, id)
            .ok_or_else(|| not_found(kind.noun, id))?;
        let mut body = rec.body.clone();
        let out = change(&mut body)?;
        Ok((self.put(ctx, rec, body)?, out))
    }

    pub fn delete(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        let rec = self
            .record(ctx, kind, id)
            .ok_or_else(|| not_found(kind.noun, id))?;
        if !kind.tombstone.is_empty() {
            if rec.body["lifecycleState"] == kind.tombstone {
                return Err(not_found(kind.noun, id));
            }
            let mut body = rec.body.clone();
            body["lifecycleState"] = json!(kind.tombstone);
            return self.put(ctx, rec, body);
        }
        self.engine
            .delete(&ctx.sandbox, &store_type(kind.ocid), &rec.id);
        Ok(rec.body)
    }

    /// Moves a resource to another compartment (`ChangeXCompartment`).
    pub fn change_compartment(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        compartment: &str,
    ) -> Result<(), CloudError> {
        let rec = self
            .record(ctx, kind, id)
            .ok_or_else(|| not_found(kind.noun, id))?;
        let mut body = rec.body.clone();
        body["compartmentId"] = json!(compartment);
        self.engine
            .delete(&ctx.sandbox, &store_type(kind.ocid), &rec.id);
        let t = CrudTarget {
            id: rec.id.clone(),
            name: rec.id.clone(),
            parent: compartment.to_string(),
        };
        self.engine
            .create(&ctx.sandbox, &store_type(kind.ocid), &t, body)?;
        Ok(())
    }

    /// The `parent` resource that `body[key]` names, after copying its `fields` into `body`
    /// where `body` lacks them.
    pub fn inherit(
        &self,
        ctx: &RequestContext,
        parent: &Kind,
        body: &mut Value,
        key: &str,
        fields: &[&str],
    ) -> Result<Value, CloudError> {
        let id = body[key].as_str().unwrap_or_default().to_string();
        let p = self.get(ctx, parent, &id)?;
        if let Some(b) = body.as_object_mut() {
            for f in fields {
                if b.get(*f).is_none_or(Value::is_null) {
                    b.insert((*f).to_string(), p[*f].clone());
                }
            }
        }
        Ok(p)
    }

    /// 409 while any `child` resource has `field` equal to `id`.
    pub fn refuse_children(
        &self,
        ctx: &RequestContext,
        child: &Kind,
        field: &str,
        id: &str,
    ) -> Result<(), CloudError> {
        if self.all(ctx, child, None).iter().any(|c| c[field] == id) {
            return Err(conflict(format!(
                "{id} still has {} and cannot be deleted",
                child.plural
            )));
        }
        Ok(())
    }

    /// 409 when a `kind` resource in the same compartment already has `body[field]`.
    pub fn refuse_duplicate(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        body: &Value,
        field: &str,
        scope: &str,
    ) -> Result<(), CloudError> {
        let want = &body[field];
        if !want.is_null()
            && self
                .all(ctx, kind, None)
                .iter()
                .any(|r| r[field] == *want && r[scope] == body[scope])
        {
            return Err(conflict(format!(
                "A {} named {want} already exists",
                kind.noun
            )));
        }
        Ok(())
    }

    /// Records a finished work request for `action` (`CREATED`, `UPDATED`, `DELETED`) on `res`.
    pub fn work_request(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        action: &str,
        res: &Value,
    ) -> Result<String, CloudError> {
        let id = self.new_ocid(ctx, "workrequest");
        let now = self.now();
        let operation = match action {
            "CREATED" => "CREATE",
            "UPDATED" => "UPDATE",
            _ => "DELETE",
        };
        let wr = json!({
            "id": id,
            "operationType": if kind.noun_first {
                format!("{}_{operation}", kind.noun.to_ascii_uppercase())
            } else {
                format!("{operation}_{}", screaming_snake(kind.noun))
            },
            "status": "SUCCEEDED",
            "compartmentId": res["compartmentId"],
            "resources": [{
                "entityType": kind.entity_type(),
                "actionType": action,
                "identifier": res["id"],
                "entityUri": format!("/{}/{}", kind.plural, res["id"].as_str().unwrap_or_default()),
            }],
            "percentComplete": 100.0,
            "timeAccepted": now,
            "timeStarted": now,
            "timeFinished": now,
        });
        let compartment = res["compartmentId"].as_str().unwrap_or_default();
        let t = CrudTarget {
            id: id.clone(),
            name: id.clone(),
            parent: compartment.to_string(),
        };
        self.engine
            .create(&ctx.sandbox, &store_type("workrequest"), &t, wr)?;
        Ok(id)
    }

    /// `GetWorkRequest`, `ListWorkRequestErrors` and `ListWorkRequestLogs` for work requests
    /// recorded by [`Ocids::work_request`]; `None` for other operations.
    /// Work requests recorded for `compartment`, oldest first.
    pub fn work_requests(&self, ctx: &RequestContext, compartment: Option<&str>) -> Vec<Value> {
        let mut recs: Vec<CrudRecord> = self
            .engine
            .list(
                &ctx.sandbox,
                &store_type("workrequest"),
                compartment.unwrap_or(""),
            )
            .into_iter()
            .filter(|r| compartment.is_none_or(|c| r.parent == c))
            .collect();
        recs.sort_by_key(|r| r.created);
        recs.into_iter().map(|r| r.body).collect()
    }

    pub fn serve_work_requests(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        let id = input.param("workRequestId").unwrap_or_default();
        let wr = || {
            self.engine
                .get(&ctx.sandbox, &store_type("workrequest"), id)
                .map(|r| r.body)
                .ok_or_else(|| not_found("WorkRequest", id))
        };
        Some(match op {
            "GetWorkRequest" => wr().map(OpOutput::json),
            "ListWorkRequestErrors" | "ListWorkRequestLogs" => {
                wr().map(|_| OpOutput::json(json!([])))
            }
            _ => return None,
        })
    }

    /// Serves the five standard operations for the kind `op` names. `fill` adds a kind's
    /// computed fields to a create body (and may reject it); `None` means `op` is not standard.
    pub fn serve(
        &self,
        ctx: &RequestContext,
        kinds: &[Kind],
        op: &str,
        input: &OpInput,
        fill: &Fill<'_>,
    ) -> Option<Result<OpOutput, CloudError>> {
        let (verb, kind) = classify(kinds, op)?;
        let id = || input.param(kind.param).unwrap_or_default().to_string();
        Some(match verb {
            "Create" => {
                let mut body = input.body.as_object().cloned().unwrap_or_default();
                for (k, v) in &input.path_params {
                    body.entry(k.clone()).or_insert_with(|| json!(v));
                }
                fill(kind, &mut body)
                    .and_then(|()| self.create(ctx, kind, body))
                    .and_then(|v| {
                        let wr = self.work_request(ctx, kind, "CREATED", &v)?;
                        Ok(one(v).with_header(WORK_REQUEST, wr))
                    })
            }
            "Get" => self.get(ctx, kind, &id()).map(one),
            "List" => Ok(OpOutput::json(Value::Array(self.list(ctx, kind, input)))),
            "Update" => self.update(ctx, kind, &id(), &input.body).and_then(|v| {
                let wr = self.work_request(ctx, kind, "UPDATED", &v)?;
                Ok(one(v).with_header(WORK_REQUEST, wr))
            }),
            "Delete" => self.delete(ctx, kind, &id()).and_then(|v| {
                let wr = self.work_request(ctx, kind, "DELETED", &v)?;
                Ok(OpOutput::empty(204).with_header(WORK_REQUEST, wr))
            }),
            "Change" => {
                let target = input.body["compartmentId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.change_compartment(ctx, kind, &id(), &target)
                    .map(|()| OpOutput::empty(200))
            }
            _ => return None,
        })
    }
}

/// `LogGroup` as `LOG_GROUP`; `DbSystem` keeps its published `DBSYSTEM` spelling.
fn screaming_snake(noun: &str) -> String {
    if noun == "DbSystem" {
        return "DBSYSTEM".to_string();
    }
    let mut out = String::new();
    for (i, c) in noun.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// Header naming the work request of an asynchronous operation.
pub const WORK_REQUEST: &str = "opc-work-request-id";

/// Inserts each field of `defaults` that `body` lacks or holds as null.
pub fn defaults(body: &mut Map<String, Value>, defaults: Value) {
    if let Value::Object(d) = defaults {
        for (k, v) in d {
            if body.get(&k).is_none_or(Value::is_null) {
                body.insert(k, v);
            }
        }
    }
}

/// The verb and kind of a standard operation (`ListVcns` → `("List", Vcn)`).
pub fn classify<'k>(kinds: &'k [Kind], op: &str) -> Option<(&'static str, &'k Kind)> {
    for verb in ["Create", "Get", "List", "Update", "Delete"] {
        if let Some(noun) = op.strip_prefix(verb) {
            let found = kinds.iter().find(|k| {
                if verb == "List" {
                    k.plural == noun
                } else {
                    k.noun == noun
                }
            });
            return found.map(|k| (verb, k));
        }
    }
    let noun = op.strip_prefix("Change")?.strip_suffix("Compartment")?;
    kinds.iter().find(|k| k.noun == noun).map(|k| ("Change", k))
}

/// A single resource with its `etag` header.
pub fn one(v: Value) -> OpOutput {
    let etag = v["timeUpdated"]
        .as_str()
        .or(v["timeCreated"].as_str())
        .unwrap_or_default()
        .to_string();
    OpOutput::json(v).with_header("etag", etag)
}
