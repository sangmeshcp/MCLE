#![forbid(unsafe_code)]

//! EventBridge Pipes. `run.rs` polls each running pipe's source and delivers its batches, all as
//! the pipe's role, through the services' own operations.

#[path = "../gen/mod.rs"]
pub mod gen;

mod run;
mod source;
mod spec;
mod template;

use mcle_engine_crud::CrudEngine;
use mcle_engine_kvdoc::KvdocEngine;
use mcle_engine_log::LogEngine;
use mcle_engine_queue::QueueEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use source::{Position, Source};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

const MAX_PIPES: usize = 1000;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Pipe {
    arn: String,
    name: String,
    description: Option<String>,
    desired: String,
    source: String,
    source_parameters: Value,
    enrichment: Option<String>,
    enrichment_parameters: Value,
    target: String,
    target_parameters: Value,
    role: String,
    tags: BTreeMap<String, String>,
    created_ms: i64,
    modified_ms: i64,
    /// Raised by an update; a batch read for an older one is dropped.
    version: u64,
    state_reason: Option<String>,
}

pub struct Pipes {
    pub(crate) host: Host,
    pub(crate) pipes: Store<Pipe>,
    pub(crate) positions: Store<Position>,
    pub(crate) queues: QueueEngine,
    pub(crate) logs: LogEngine,
    pub(crate) kvdoc: KvdocEngine,
    pub(crate) tables: CrudEngine,
    lock: Mutex<()>,
    pub(crate) runner: run::Runner,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new(Pipes {
        host: host.clone(),
        pipes: Store::new(host.state.clone(), "pipes-pipes"),
        positions: Store::new(host.state.clone(), "pipes-positions"),
        queues: QueueEngine::new(host),
        logs: LogEngine::new(host),
        kvdoc: KvdocEngine::new(host),
        tables: CrudEngine::new(host),
        lock: Mutex::new(()),
        runner: run::Runner::default(),
    })))
}

struct Service(Arc<Pipes>);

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
        self.0.restart(sandboxes);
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
        let out = match meta.name {
            "CreatePipe" => s.create(ctx, &input).await,
            "UpdatePipe" => s.update(ctx, &input).await,
            "DescribePipe" => s.describe(ctx, &input),
            "DeletePipe" => s.delete(ctx, &input),
            "StartPipe" => s.set_state(ctx, &input, "RUNNING"),
            "StopPipe" => s.set_state(ctx, &input, "STOPPED"),
            "ListPipes" => s.list(ctx, &input),
            "TagResource" => s.tag(ctx, &input),
            "UntagResource" => s.untag(ctx, &input),
            "ListTagsForResource" => s
                .tagged(ctx, &input)
                .map(|(_, p)| json!({ "tags": p.tags })),
            name => Err(CloudError::not_implemented("pipes", name)),
        }?;
        s.watch(&ctx.sandbox);
        Ok(OpOutput::json(out))
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(name: &str) -> CloudError {
    CloudError::not_found(format!("Pipe {name} does not exist.")).with_code("NotFoundException")
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn key(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = location(ctx);
    format!("{account}/{region}/{name}")
}

fn seconds(ms: i64) -> f64 {
    ms as f64 / 1000.0
}

fn desired(v: &Value) -> Result<Option<&str>, CloudError> {
    match v.as_str() {
        None => Ok(None),
        Some(s @ ("RUNNING" | "STOPPED")) => Ok(Some(s)),
        Some(_) => Err(invalid("DesiredState must be RUNNING or STOPPED")),
    }
}

fn tags_of(v: &Value) -> Result<BTreeMap<String, String>, CloudError> {
    let mut out = BTreeMap::new();
    for (k, v) in v.as_object().into_iter().flatten() {
        match v.as_str() {
            Some(v) if (1..=128).contains(&k.len()) && v.len() <= 256 => {
                out.insert(k.clone(), v.to_string());
            }
            _ => {
                return Err(invalid(
                    "a tag value must be a string of at most 256 characters",
                ))
            }
        }
    }
    if out.len() > 50 {
        return Err(invalid("a resource can have at most 50 tags"));
    }
    Ok(out)
}

impl Pipes {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn now_ms(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    fn load(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Pipe), CloudError> {
        let name = input.param("Name").unwrap_or_default();
        let k = key(ctx, name);
        let pipe = self
            .pipes
            .get(&ctx.sandbox, &k)
            .ok_or_else(|| missing(name))?;
        Ok((k, pipe))
    }

    /// The members a create or update sets, checked.
    fn check(&self, pipe: &Pipe) -> Result<Source, CloudError> {
        let source = spec::source_of(&pipe.source).ok_or_else(|| {
            invalid(format!(
                "MCLE polls SQS queues, Kinesis streams and DynamoDB streams, not {}",
                pipe.source
            ))
        })?;
        spec::check_source_parameters(source, &pipe.source_parameters)?;
        spec::check_enrichment(pipe.enrichment.as_deref(), &pipe.enrichment_parameters)?;
        spec::check_target(&pipe.target, &pipe.target_parameters)?;
        if pipe.description.as_ref().is_some_and(|d| d.len() > 512) {
            return Err(invalid("Description is longer than 512 characters"));
        }
        Ok(source)
    }

    fn state_view(p: &Pipe) -> Value {
        json!({
            "Arn": p.arn, "Name": p.name, "DesiredState": p.desired, "CurrentState": p.desired,
            "CreationTime": seconds(p.created_ms), "LastModifiedTime": seconds(p.modified_ms),
        })
    }

    async fn create(
        self: &Arc<Self>,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let name = input.param("Name").unwrap_or_default();
        let valid = (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
        if !valid {
            return Err(invalid(
                "Name must be 1 to 64 letters, digits, '-', '_' or '.'",
            ));
        }
        let b = &input.body;
        for member in ["LogConfiguration", "KmsKeyIdentifier"] {
            if !b[member].is_null() {
                return Err(invalid(format!("MCLE does not support {member} on a pipe")));
            }
        }
        let required = |m: &str| {
            b[m].as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| invalid(format!("{m} is required")))
        };
        let (account, region) = location(ctx);
        let now = self.now_ms();
        let pipe = Pipe {
            arn: format!("arn:aws:pipes:{region}:{account}:pipe/{name}"),
            name: name.into(),
            description: b["Description"].as_str().map(str::to_string),
            desired: desired(&b["DesiredState"])?.unwrap_or("RUNNING").into(),
            source: required("Source")?,
            source_parameters: b["SourceParameters"].clone(),
            enrichment: b["Enrichment"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            enrichment_parameters: b["EnrichmentParameters"].clone(),
            target: required("Target")?,
            target_parameters: b["TargetParameters"].clone(),
            role: required("RoleArn")?,
            tags: tags_of(&b["Tags"])?,
            created_ms: now,
            modified_ms: now,
            version: 1,
            state_reason: None,
        };
        let source = self.check(&pipe)?;
        mcle_cloud_aws::targets::pass_role(&self.host, ctx, &pipe.role, "pipes.amazonaws.com")
            .await?;
        let position = self.start_position(&ctx.sandbox, source, &pipe)?;

        let _guard = self.lock();
        let k = key(ctx, name);
        if self.pipes.get(&ctx.sandbox, &k).is_some() {
            return Err(CloudError::conflict(format!("Pipe {name} already exists."))
                .with_code("ConflictException"));
        }
        if self.pipes.list(&ctx.sandbox, "").len() >= MAX_PIPES {
            return Err(
                CloudError::invalid("too many pipes").with_code("ServiceQuotaExceededException")
            );
        }
        self.positions.put(&ctx.sandbox, &k, &position)?;
        self.pipes.put(&ctx.sandbox, &k, &pipe)?;
        Ok(Self::state_view(&pipe))
    }

    async fn update(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (k, old) = self.load(ctx, input)?;
        let b = &input.body;
        for member in ["LogConfiguration", "KmsKeyIdentifier"] {
            if !b[member].is_null() {
                return Err(invalid(format!("MCLE does not support {member} on a pipe")));
            }
        }
        let mut pipe = old.clone();
        pipe.role = b["RoleArn"]
            .as_str()
            .ok_or_else(|| invalid("RoleArn is required"))?
            .to_string();
        if let Some(d) = desired(&b["DesiredState"])? {
            pipe.desired = d.into();
        }
        if let Some(d) = b["Description"].as_str() {
            pipe.description = Some(d.into());
        }
        if let Some(t) = b["Target"].as_str() {
            pipe.target = t.into();
        }
        if let Some(e) = b["Enrichment"].as_str() {
            pipe.enrichment = Some(e.to_string()).filter(|e| !e.is_empty());
        }
        // A parameter object replaces the old one; where the source started cannot change.
        if !b["SourceParameters"].is_null() {
            let mut next = b["SourceParameters"].clone();
            if let Some(source) = spec::source_of(&old.source) {
                let member = spec::source_member(source);
                for fixed in ["StartingPosition", "StartingPositionTimestamp"] {
                    let value = old.source_parameters[member][fixed].clone();
                    if !value.is_null() && next.is_object() {
                        next[member][fixed] = value;
                    }
                }
            }
            pipe.source_parameters = next;
        }
        if !b["EnrichmentParameters"].is_null() {
            pipe.enrichment_parameters = b["EnrichmentParameters"].clone();
        }
        if !b["TargetParameters"].is_null() {
            pipe.target_parameters = b["TargetParameters"].clone();
        }
        self.check(&pipe)?;
        mcle_cloud_aws::targets::pass_role(&self.host, ctx, &pipe.role, "pipes.amazonaws.com")
            .await?;
        pipe.modified_ms = self.now_ms();
        pipe.version += 1;
        pipe.state_reason = None;
        let _guard = self.lock();
        if self.pipes.get(&ctx.sandbox, &k).is_none() {
            return Err(missing(&old.name));
        }
        self.pipes.put(&ctx.sandbox, &k, &pipe)?;
        Ok(Self::state_view(&pipe))
    }

    fn describe(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (_, p) = self.load(ctx, input)?;
        let mut out = Self::state_view(&p);
        out["Source"] = json!(p.source);
        out["Target"] = json!(p.target);
        out["RoleArn"] = json!(p.role);
        out["Tags"] = json!(p.tags);
        for (k, v) in [
            ("Description", json!(p.description)),
            ("Enrichment", json!(p.enrichment)),
            ("SourceParameters", p.source_parameters),
            ("EnrichmentParameters", p.enrichment_parameters),
            ("TargetParameters", p.target_parameters),
            ("StateReason", json!(p.state_reason)),
        ] {
            if !v.is_null() {
                out[k] = v;
            }
        }
        Ok(out)
    }

    fn delete(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, p) = self.load(ctx, input)?;
        self.pipes.delete(&ctx.sandbox, &k);
        self.positions.delete(&ctx.sandbox, &k);
        let mut out = Self::state_view(&p);
        out["CurrentState"] = json!("DELETING");
        Ok(out)
    }

    fn set_state(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        state: &str,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, mut p) = self.load(ctx, input)?;
        p.desired = state.into();
        p.modified_ms = self.now_ms();
        p.state_reason = None;
        self.pipes.put(&ctx.sandbox, &k, &p)?;
        Ok(Self::state_view(&p))
    }

    fn list(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let limit = match input.query("Limit") {
            None => 100,
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| invalid("Limit must be between 1 and 100"))?,
        };
        let q = |name: &str| input.query(name).unwrap_or_default();
        let state = input
            .query("CurrentState")
            .or_else(|| input.query("DesiredState"));
        let after = q("NextToken");
        let mut found = self
            .pipes
            .list(&ctx.sandbox, &key(ctx, ""))
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| {
                p.name.as_str() > after
                    && p.name.starts_with(q("NamePrefix"))
                    && p.source.starts_with(q("SourcePrefix"))
                    && p.target.starts_with(q("TargetPrefix"))
                    && state.is_none_or(|s| s == p.desired)
            });
        let page: Vec<Pipe> = found.by_ref().take(limit).collect();
        let views: Vec<Value> = page
            .iter()
            .map(|p| {
                let mut v = Self::state_view(p);
                v["Source"] = json!(p.source);
                v["Target"] = json!(p.target);
                if let Some(e) = &p.enrichment {
                    v["Enrichment"] = json!(e);
                }
                v
            })
            .collect();
        let mut out = json!({ "Pipes": views });
        if found.next().is_some() {
            out["NextToken"] = json!(page.last().map(|p| &p.name));
        }
        Ok(out)
    }

    fn tagged(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Pipe), CloudError> {
        let arn = input.param("resourceArn").unwrap_or_default();
        let name = arn.split_once(":pipe/").map_or("", |(_, n)| n);
        let k = key(ctx, name);
        let pipe = self
            .pipes
            .get(&ctx.sandbox, &k)
            .filter(|p| p.arn == arn)
            .ok_or_else(|| missing(arn))?;
        Ok((k, pipe))
    }

    fn tag(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, mut p) = self.tagged(ctx, input)?;
        p.tags.extend(tags_of(&input.body["tags"])?);
        if p.tags.len() > 50 {
            return Err(invalid("a resource can have at most 50 tags"));
        }
        self.pipes.put(&ctx.sandbox, &k, &p)?;
        Ok(json!({}))
    }

    fn untag(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (k, mut p) = self.tagged(ctx, input)?;
        for (name, value) in &input.query {
            if name == "tagKeys" {
                p.tags.remove(value);
            }
        }
        self.pipes.put(&ctx.sandbox, &k, &p)?;
        Ok(json!({}))
    }
}
