#![forbid(unsafe_code)]
//! AWS Batch: compute environments, job queues, job definitions, scheduling policies and jobs.
//! Jobs run as containers on the compute engine; compute environments only describe capacity.

#[path = "../gen/mod.rs"]
pub mod gen;

mod consumable;
mod definitions;
mod jobs;
mod queues;
mod scheduler;
mod spec;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard};

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns| Store::new(host.state.clone(), ns);
    Arc::new(Service(Arc::new(Batch {
        host: host.clone(),
        environments: store("batch-environments"),
        queues: store("batch-queues"),
        policies: store("batch-policies"),
        definitions: store("batch-definitions"),
        jobs: store("batch-jobs"),
        consumables: store("batch-consumables"),
        lock: Mutex::new(()),
        waiting: scheduler::Waiting::default(),
    })))
}

/// Records are keyed `{account}/{region}/{name}`; job definitions `.../{name}:{revision}`.
pub(crate) struct Batch {
    pub host: Host,
    pub environments: Store<Value>,
    pub queues: Store<Value>,
    pub policies: Store<Value>,
    pub definitions: Store<Value>,
    pub jobs: Store<Value>,
    pub consumables: Store<Value>,
    lock: Mutex<()>,
    /// Where jobs are waiting to be started.
    pub waiting: scheduler::Waiting,
}

/// An account and region of one sandbox.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place {
    pub sb: SandboxId,
    pub account: String,
    pub region: String,
}

impl Place {
    pub fn of(ctx: &RequestContext) -> Place {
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

    pub fn key(&self, name: &str) -> String {
        format!("{}/{}/{name}", self.account, self.region)
    }

    pub fn prefix(&self) -> String {
        self.key("")
    }

    pub fn arn(&self, resource: &str) -> String {
        format!("arn:aws:batch:{}:{}:{resource}", self.region, self.account)
    }
}

struct Service(Arc<Batch>);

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
        let b = &input.body;
        let out = match meta.name {
            "SubmitJob" => s.submit_job(ctx, b).await,
            "DescribeJobs" => s.describe_jobs(&place, b),
            "ListJobs" => s.list_jobs(&place, b),
            "CancelJob" => s.stop_job(&place, b, false),
            "TerminateJob" => s.stop_job(&place, b, true),
            "CancelJobs" => s.stop_jobs(&place, b, false),
            "TerminateJobs" => s.stop_jobs(&place, b, true),
            "CreateConsumableResource" => s.create_consumable(&place, b),
            "DescribeConsumableResource" => s.describe_consumable(&place, b),
            "ListConsumableResources" => s.list_consumables(&place, b),
            "UpdateConsumableResource" => s.update_consumable(&place, b),
            "DeleteConsumableResource" => s.delete_consumable(&place, b),
            "ListJobsByConsumableResource" => s.jobs_by_consumable(&place, b),
            "CreateComputeEnvironment" => s.create_environment(&place, b),
            "DescribeComputeEnvironments" => s.describe_environments(&place, b),
            "UpdateComputeEnvironment" => s.update_environment(&place, b),
            "DeleteComputeEnvironment" => s.delete_environment(&place, b),
            "CreateJobQueue" => s.create_queue(&place, b),
            "DescribeJobQueues" => s.describe_queues(&place, b),
            "UpdateJobQueue" => s.update_queue(&place, b),
            "DeleteJobQueue" => s.delete_queue(&place, b),
            "CreateSchedulingPolicy" => s.create_policy(&place, b),
            "DescribeSchedulingPolicies" => s.describe_policies(&place, b),
            "ListSchedulingPolicies" => s.list_policies(&place, b),
            "UpdateSchedulingPolicy" => s.update_policy(&place, b),
            "DeleteSchedulingPolicy" => s.delete_policy(&place, b),
            "RegisterJobDefinition" => s.register(&place, b),
            "DescribeJobDefinitions" => s.describe_definitions(&place, b),
            "DeregisterJobDefinition" => s.deregister(&place, b),
            "TagResource" => s.tag(&place, &input),
            "UntagResource" => s.untag(&place, &input),
            "ListTagsForResource" => s.list_tags(&place, &input),
            name => Err(CloudError::not_implemented("batch", name)),
        }?;
        // Capacity, a queue or a dependency may have changed.
        s.pump(&place).await;
        Ok(OpOutput::json(out))
    }
}

/// Batch reports nearly every refusal as a `ClientException`.
pub(crate) fn refused(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ClientException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// The name or ARN's name part of a reference to a resource of `kind`.
pub(crate) fn short<'a>(reference: &'a str, kind: &str) -> &'a str {
    match reference.split_once(&format!(":{kind}/")) {
        Some((_, name)) => name,
        None => reference,
    }
}

pub(crate) fn valid_name(what: &str, name: &str) -> Result<(), CloudError> {
    let ok = (1..=128).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
    ok.then_some(()).ok_or_else(|| {
        refused(format!(
            "{what} name must be up to 128 letters, numbers, hyphens and underscores"
        ))
    })
}

/// A page of `items`, which are sorted by their key; the token is the last key returned.
pub(crate) fn page(
    b: &Value,
    member: &str,
    items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match &b["maxResults"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| refused("maxResults must be between 1 and 100"))? as usize,
    };
    let after = text(&b["nextToken"]);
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

/// `old` with the tags of `given`.
pub(crate) fn tags(given: &Value, mut old: Map<String, Value>) -> Result<Value, CloudError> {
    for (k, v) in given.as_object().into_iter().flatten() {
        let ok = (1..=128).contains(&k.len())
            && !k.starts_with("aws:")
            && v.as_str().is_some_and(|v| v.len() <= 256);
        if !ok {
            return Err(refused(format!("Invalid tag {k}")));
        }
        old.insert(k.clone(), v.clone());
    }
    if old.len() > 50 {
        return Err(refused("A resource can have at most 50 tags"));
    }
    Ok(Value::Object(old))
}

impl Batch {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The store and record key of a tagged resource.
    fn tagged(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<(&Store<Value>, String, Value), CloudError> {
        let arn = input.param("resourceArn").unwrap_or_default();
        let resource = arn.strip_prefix(&place.arn("")).unwrap_or_default();
        let (kind, name) = resource.split_once('/').unwrap_or_default();
        let store = match kind {
            "compute-environment" => &self.environments,
            "job-queue" => &self.queues,
            "scheduling-policy" => &self.policies,
            "job-definition" => &self.definitions,
            "job" => &self.jobs,
            "consumable-resource" => &self.consumables,
            _ => return Err(refused(format!("{arn} is not a Batch resource ARN here"))),
        };
        let key = place.key(name);
        match store.get(&place.sb, &key) {
            Some(record) => Ok((store, key, record)),
            None => Err(refused(format!("{arn} does not exist"))),
        }
    }

    fn tag(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (store, key, mut record) = self.tagged(place, input)?;
        let old = record["tags"].as_object().cloned().unwrap_or_default();
        record["tags"] = tags(&input.body["tags"], old)?;
        store.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }

    fn untag(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (store, key, mut record) = self.tagged(place, input)?;
        if let Some(all) = record["tags"].as_object_mut() {
            for (k, v) in &input.query {
                if k == "tagKeys" {
                    all.remove(v);
                }
            }
        }
        store.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }

    fn list_tags(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let (_, _, record) = self.tagged(place, input)?;
        let all = record.get("tags").filter(|t| t.is_object()).cloned();
        Ok(json!({ "tags": all.unwrap_or_else(|| json!({})) }))
    }
}
