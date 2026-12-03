//! OCID-addressed resources as most OCI APIs serve them: `CreateX` returns the resource with a
//! new OCID, `GetX`/`UpdateX`/`DeleteX` take it as a path parameter, `ListXs` filters by
//! compartment and query fields, and every resource carries a `lifecycleState`. Records live
//! in the shared CRUD store under `oci.<ocid type>`, keyed by OCID, parented by compartment.

use crate::{ts, DEFAULT_REGION};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudError, CrudRecord, CrudTarget, Host, OpInput, OpOutput, RequestContext, Scope,
};
use serde_json::{json, Map, Value};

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
        for k in ["freeformTags", "definedTags"] {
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
            .collect();
        recs.sort_by_key(|r| r.created);
        recs.into_iter().map(|r| r.body).collect()
    }

    /// `ListXs`: compartment plus any other query parameter that names a body field.
    pub fn list(&self, ctx: &RequestContext, kind: &Kind, input: &OpInput) -> Vec<Value> {
        let filters: Vec<(String, String)> = input
            .query
            .iter()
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
        let rec = self
            .record(ctx, kind, id)
            .ok_or_else(|| not_found(kind.noun, id))?;
        let mut body = rec.body.clone();
        if let (Some(b), Some(p)) = (body.as_object_mut(), patch.as_object()) {
            for (k, v) in p {
                if k != "id" && !v.is_null() {
                    b.insert(k.clone(), v.clone());
                }
            }
        }
        self.put(ctx, rec, body)
    }

    /// Replaces a stored resource's body.
    pub fn put(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<Value, CloudError> {
        Ok(self.engine.replace(&ctx.sandbox, rec, body)?.body)
    }

    pub fn delete(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        let rec = self
            .record(ctx, kind, id)
            .ok_or_else(|| not_found(kind.noun, id))?;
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
                fill(kind, &mut body)
                    .and_then(|()| self.create(ctx, kind, body))
                    .map(one)
            }
            "Get" => self.get(ctx, kind, &id()).map(one),
            "List" => Ok(OpOutput::json(Value::Array(self.list(ctx, kind, input)))),
            "Update" => self.update(ctx, kind, &id(), &input.body).map(one),
            "Delete" => self.delete(ctx, kind, &id()).map(|_| OpOutput::empty(204)),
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
