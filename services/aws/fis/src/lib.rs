#![forbid(unsafe_code)]
//! Fault Injection Service: experiment templates, and experiments whose actions act on MCLE's
//! own resources as the experiment's role.

#[path = "../gen/mod.rs"]
pub mod gen;

mod run;
mod template;

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns| Store::new(host.state.clone(), ns);
    Arc::new(Service(Arc::new(Fis {
        host: host.clone(),
        templates: store("fis-templates"),
        experiments: store("fis-experiments"),
        live: Mutex::default(),
        lock: Mutex::new(()),
    })))
}

/// Records are keyed `{account}/{region}/{id}`.
pub(crate) struct Fis {
    pub host: Host,
    pub templates: Store<Value>,
    pub experiments: Store<Value>,
    /// Experiments with a task running them.
    pub live: Mutex<BTreeSet<String>>,
    lock: Mutex<()>,
}

#[derive(Clone)]
pub(crate) struct Place {
    pub sb: SandboxId,
    pub account: String,
    pub region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    pub fn key(&self, id: &str) -> String {
        format!("{}/{}/{id}", self.account, self.region)
    }

    pub fn arn(&self, resource: &str) -> String {
        format!("arn:aws:fis:{}:{}:{resource}", self.region, self.account)
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

pub(crate) fn missing(kind: &str, id: &str) -> CloudError {
    CloudError::not_found(format!("{kind} {id} does not exist"))
        .with_code("ResourceNotFoundException")
}

pub(crate) fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message).with_code("ConflictException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// The record without the members MCLE keeps for itself.
pub(crate) fn public(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(o) = out.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    out
}

pub(crate) fn tags(given: &Value, mut old: Map<String, Value>) -> Result<Value, CloudError> {
    for (k, v) in given.as_object().into_iter().flatten() {
        if k.is_empty() || k.len() > 128 || !v.as_str().is_some_and(|v| v.len() <= 256) {
            return Err(invalid(format!("Invalid tag {k}")));
        }
        old.insert(k.clone(), v.clone());
    }
    if old.len() > 50 {
        return Err(invalid("A resource can have at most 50 tags"));
    }
    Ok(Value::Object(old))
}

/// A page of `items`, sorted by key; the token is the last key returned.
fn page(
    input: &OpInput,
    member: &str,
    mut items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match input.query("maxResults") {
        None => 100,
        Some(n) => n
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("maxResults must be from 1 to 100"))?,
    };
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let after = input.query("nextToken").unwrap_or_default();
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let mut body = json!({ member: out });
    if let (Some(_), Some(last)) = (rest.next(), last) {
        body["nextToken"] = json!(last);
    }
    Ok(body)
}

impl Fis {
    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn list(&self, place: &Place, input: &OpInput, experiments: bool) -> Result<Value, CloudError> {
        let (store, member, extra) = if experiments {
            (
                &self.experiments,
                "experiments",
                ["experimentTemplateId", "state", "experimentOptions"],
            )
        } else {
            (
                &self.templates,
                "experimentTemplates",
                ["description", "lastUpdateTime", "lastUpdateTime"],
            )
        };
        let wanted = input.query("experimentTemplateId");
        let items = store
            .list(&place.sb, &place.key(""))
            .into_iter()
            .filter(|(_, r)| wanted.is_none_or(|w| r["experimentTemplateId"] == w))
            .map(|(k, r)| {
                let mut out = json!({
                    "id": r["id"], "arn": r["arn"],
                    "creationTime": r["creationTime"], "tags": r["tags"],
                });
                for name in extra {
                    out[name] = r[name].clone();
                }
                (k, out)
            })
            .collect();
        page(input, member, items)
    }

    /// The store and record of a tagged resource.
    fn tagged(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<(&Store<Value>, String, Value), CloudError> {
        let arn = input.param("resourceArn").unwrap_or_default();
        let resource = arn.strip_prefix(&place.arn("")).unwrap_or_default();
        let (kind, id) = resource.split_once('/').unwrap_or_default();
        let store = match kind {
            "experiment-template" => &self.templates,
            "experiment" => &self.experiments,
            _ => return Err(missing("Resource", arn)),
        };
        let key = place.key(id);
        match store.get(&place.sb, &key) {
            Some(r) => Ok((store, key, r)),
            None => Err(missing("Resource", arn)),
        }
    }

    fn tag_op(&self, place: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (store, key, mut record) = self.tagged(place, input)?;
        let old = record["tags"].as_object().cloned().unwrap_or_default();
        match op {
            "ListTagsForResource" => return Ok(json!({ "tags": old })),
            "TagResource" => record["tags"] = tags(&input.body["tags"], old)?,
            _ => {
                let mut left = old;
                for (k, v) in &input.query {
                    if k == "tagKeys" {
                        left.remove(v);
                    }
                }
                record["tags"] = Value::Object(left);
            }
        }
        store.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }
}

struct Service(Arc<Fis>);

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

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let s = &self.0;
        let place = Place::of(ctx);
        let out = match meta.name {
            "CreateExperimentTemplate" | "UpdateExperimentTemplate" => {
                if let Some(role) = input.body["roleArn"].as_str() {
                    mcle_cloud_aws::targets::pass_role(&s.host, ctx, role, "fis.amazonaws.com")
                        .await?;
                }
                if meta.name == "CreateExperimentTemplate" {
                    s.create_template(&place, &input.body)
                } else {
                    s.update_template(&place, &input)
                }
            }
            "GetExperimentTemplate" => s.get_template(&place, &input),
            "DeleteExperimentTemplate" => s.delete_template(&place, &input),
            "ListExperimentTemplates" => s.list(&place, &input, false),
            "StartExperiment" => s.start_experiment(&place, &input.body).await,
            "GetExperiment" => s.get_experiment(&place, &input),
            "StopExperiment" => s.stop_experiment(&place, &input),
            "ListExperiments" => s.list(&place, &input, true),
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                s.tag_op(&place, meta.name, &input)
            }
            name => Err(CloudError::not_implemented("fis", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}
