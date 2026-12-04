//! Records for IBM Cloud services that keep their resources as JSON documents, keyed by
//! kind and id. Services shape bodies themselves; this module stores them, scopes them to
//! the sandbox and serializes read-modify-write.

use crate::access::not_found;
use crate::{DEFAULT_ACCOUNT, DEFAULT_REGION, DEFAULT_RESOURCE_GROUP};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, Host, OpOutput, RequestContext, Scope, Store};
use serde_json::{json, Value};
use std::sync::Mutex;

pub const NS: &str = "ibm-records";

static WRITES: Mutex<()> = Mutex::new(());

/// A kind of record: its store key and the noun used in error messages.
#[derive(Clone, Copy, Debug)]
pub struct Kind {
    pub key: &'static str,
    pub noun: &'static str,
}

impl Kind {
    pub const fn new(key: &'static str, noun: &'static str) -> Self {
        Kind { key, noun }
    }
}

/// Resource Controller instances, which instance-scoped services look up by GUID.
pub const RESOURCE_INSTANCE: Kind = Kind::new("resource-instance", "Resource instance");

#[derive(Clone)]
pub struct Records {
    host: Host,
    store: Store<Value>,
}

impl Records {
    pub fn new(host: &Host) -> Self {
        Records {
            host: host.clone(),
            store: Store::new(host.state.clone(), NS),
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn uuid(&self) -> String {
        self.host.ids.uuid().to_string()
    }

    pub fn now(&self) -> String {
        crate::ts(self.host.clock.now())
    }

    pub fn find(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Option<Value> {
        self.store.get(&ctx.sandbox, &format!("{}/{id}", kind.key))
    }

    pub fn get(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.find(ctx, kind, id)
            .ok_or_else(|| not_found(kind.noun, id))
    }

    pub fn all(&self, ctx: &RequestContext, kind: &Kind) -> Vec<Value> {
        self.store
            .list(&ctx.sandbox, &format!("{}/", kind.key))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    /// Records of `kind` whose `field` equals `value`, e.g. the keys of one instance.
    pub fn children(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        field: &str,
        value: &str,
    ) -> Vec<Value> {
        let mut v: Vec<Value> = self
            .all(ctx, kind)
            .into_iter()
            .filter(|r| r.pointer(field).or(r.get(field)).and_then(Value::as_str) == Some(value))
            .collect();
        v.sort_by(|a, b| a["created_at"].as_str().cmp(&b["created_at"].as_str()));
        v
    }

    /// The live resource instance with `guid` (or CRN) of `service`.
    pub fn instance(&self, ctx: &RequestContext, service: &str, guid: &str) -> Option<Value> {
        self.find(ctx, &RESOURCE_INSTANCE, crn_instance(guid))
            .filter(|i| i["state"] != "removed" && i["resource_id"] == service)
    }

    pub fn put(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        body: &Value,
    ) -> Result<(), CloudError> {
        self.store
            .put(&ctx.sandbox, &format!("{}/{id}", kind.key), body)
    }

    /// Stores a new record; `409` if `id` is taken.
    pub fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let _guard = WRITES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.find(ctx, kind, id).is_some() {
            return Err(conflict(format!("{} {id} already exists.", kind.noun)));
        }
        self.put(ctx, kind, id, &body)?;
        Ok(body)
    }

    /// Applies `change` under a lock, so parallel changes to one record are not lost.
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
        let mut body = self.get(ctx, kind, id)?;
        let out = change(&mut body)?;
        self.put(ctx, kind, id, &body)?;
        Ok((body, out))
    }

    /// Merges the non-null fields of `patch` into the record.
    pub fn patch(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        id: &str,
        patch: &Value,
    ) -> Result<Value, CloudError> {
        let now = self.now();
        self.modify(ctx, kind, id, |b| {
            merge(b, patch);
            if b.get("updated_at").is_some() {
                b["updated_at"] = json!(now);
            }
            Ok(())
        })
        .map(|(b, ())| b)
    }

    pub fn delete(&self, ctx: &RequestContext, kind: &Kind, id: &str) -> Result<Value, CloudError> {
        self.store
            .delete(&ctx.sandbox, &format!("{}/{id}", kind.key))
            .ok_or_else(|| not_found(kind.noun, id))
    }
}

/// Copies the non-null fields of `patch` into `body`, recursing into objects.
pub fn merge(body: &mut Value, patch: &Value) {
    for (k, v) in patch.as_object().into_iter().flatten() {
        match (body.get_mut(k), v) {
            (Some(Value::Object(_)), Value::Object(_)) => {
                if let Some(b) = body.get_mut(k) {
                    merge(b, v);
                }
            }
            (_, Value::Null) => {}
            _ => body[k.as_str()] = v.clone(),
        }
    }
}

pub fn conflict(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, msg).with_code("conflict")
}

pub fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("bad_request")
}

/// `(account, resource group, region)` of the request.
pub fn scope(ctx: &RequestContext) -> (String, String, String) {
    match &ctx.scope {
        Scope::Ibm {
            account,
            resource_group,
            region,
        } => (account.clone(), resource_group.clone(), region.clone()),
        _ => (
            DEFAULT_ACCOUNT.into(),
            DEFAULT_RESOURCE_GROUP.into(),
            DEFAULT_REGION.into(),
        ),
    }
}

/// `crn:v1:bluemix:public:<service>:<location>:a/<account>:<instance>:<type>:<id>`.
pub fn crn(
    ctx: &RequestContext,
    service: &str,
    location: &str,
    instance: &str,
    ty: &str,
    id: &str,
) -> String {
    let (account, _, _) = scope(ctx);
    format!("crn:v1:bluemix:public:{service}:{location}:a/{account}:{instance}:{ty}:{id}")
}

/// The `<instance>` segment of a CRN, or the value itself when it is not one.
pub fn crn_instance(v: &str) -> &str {
    if v.starts_with("crn:") {
        v.split(':').nth(7).unwrap_or(v)
    } else {
        v
    }
}

/// The region a regional endpoint was addressed at (`us-south.kms.cloud.ibm.com`), else the
/// request's scope region.
pub fn region(ctx: &RequestContext, input: &mcle_sdk::OpInput) -> String {
    input
        .headers
        .iter()
        .find(|(k, _)| k == "host")
        .and_then(|(_, h)| h.split('.').find(|l| crate::is_region(l)))
        .map(str::to_string)
        .unwrap_or_else(|| scope(ctx).2)
}

/// `{key: [items]}` plus the paging fields IBM list responses carry.
pub fn page(key: &str, items: Vec<Value>) -> OpOutput {
    let n = items.len();
    OpOutput::json(json!({ key: items, "total_count": n, "limit": n.max(1), "offset": 0 }))
}
