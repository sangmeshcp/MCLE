#![forbid(unsafe_code)]
//! Elemental MediaConvert: queues, presets, job templates and the input policy, as records.
//! Nothing is transcoded.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const DEFAULT_QUEUE: &str = "Default";
const INPUTS: [&str; 3] = ["httpInputs", "httpsInputs", "s3Inputs"];

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(MediaConvert {
        host: host.clone(),
        records: Store::new(host.state.clone(), "mediaconvert"),
        lock: Mutex::new(()),
    })
}

struct MediaConvert {
    host: Host,
    /// Keys are `{account}/{region}/{kind}/{name}` and `{account}/{region}/policy`.
    records: Store<Value>,
    lock: Mutex<()>,
}

struct Kind {
    /// The ARN segment, and the key segment of its records.
    key: &'static str,
    one: &'static str,
    many: &'static str,
    /// Members a request sets.
    members: &'static [&'static str],
}

const QUEUE: Kind = Kind {
    key: "queues",
    one: "queue",
    many: "queues",
    members: &[
        "description",
        "concurrentJobs",
        "maximumConcurrentFeeds",
        "pricingPlan",
        "status",
    ],
};

const PRESET: Kind = Kind {
    key: "presets",
    one: "preset",
    many: "presets",
    members: &["category", "description", "settings"],
};

const TEMPLATE: Kind = Kind {
    key: "jobTemplates",
    one: "jobTemplate",
    many: "jobTemplates",
    members: &[
        "category",
        "description",
        "settings",
        "queue",
        "priority",
        "hopDestinations",
        "accelerationSettings",
        "elementalInferenceSettings",
        "statusUpdateInterval",
    ],
};

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequestException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("NotFoundException")
}

fn taken(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message.into()).with_code("ConflictException")
}

struct Place {
    sb: SandboxId,
    prefix: String,
    arn: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        Place {
            sb: ctx.sandbox.clone(),
            prefix: format!("{account}/{region}"),
            arn: format!("arn:aws:mediaconvert:{region}:{account}"),
        }
    }

    fn key(&self, kind: &Kind, name: &str) -> String {
        format!("{}/{}/{name}", self.prefix, kind.key)
    }
}

fn view(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(m) = out.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    out
}

fn check(kind: &Kind, b: &Value) -> Result<(), CloudError> {
    if !b["reservationPlanSettings"].is_null() {
        return Err(invalid("MCLE does not support reservation plans"));
    }
    if kind.key != QUEUE.key {
        return Ok(());
    }
    for (member, allowed) in [
        ("status", ["ACTIVE", "PAUSED"]),
        ("pricingPlan", ["ON_DEMAND", "RESERVED"]),
    ] {
        if b[member].as_str().is_some_and(|v| !allowed.contains(&v)) {
            return Err(invalid(format!("{member} is not valid")));
        }
    }
    if b["pricingPlan"] == "RESERVED" {
        return Err(invalid("MCLE does not support reserved queues"));
    }
    Ok(())
}

impl MediaConvert {
    fn now(&self) -> i64 {
        self.host.clock.now().unix_timestamp()
    }

    /// The account's `Default` queue exists without being created.
    fn default_queue(p: &Place) -> Value {
        json!({
            "name": DEFAULT_QUEUE,
            "arn": format!("{}:queues/{DEFAULT_QUEUE}", p.arn),
            "type": "SYSTEM",
            "status": "ACTIVE",
            "pricingPlan": "ON_DEMAND",
            "submittedJobsCount": 0,
            "progressingJobsCount": 0,
        })
    }

    fn load(&self, p: &Place, kind: &Kind, name: &str) -> Result<Value, CloudError> {
        self.records
            .get(&p.sb, &p.key(kind, name))
            .or_else(|| {
                (kind.key == QUEUE.key && name == DEFAULT_QUEUE).then(|| Self::default_queue(p))
            })
            .ok_or_else(|| missing(format!("The {} {name} was not found", kind.one)))
    }

    /// A template's queue, which it names by name or ARN.
    fn queue_exists(&self, p: &Place, b: &Value) -> Result<(), CloudError> {
        if let Some(queue) = b["queue"].as_str() {
            let name = queue
                .strip_prefix(&format!("{}:queues/", p.arn))
                .unwrap_or(queue);
            self.load(p, &QUEUE, name)?;
        }
        Ok(())
    }

    fn create(&self, p: &Place, kind: &Kind, b: &Value) -> Result<Value, CloudError> {
        check(kind, b)?;
        let name = b["name"]
            .as_str()
            .filter(|n| !n.is_empty() && !n.contains('/'))
            .ok_or_else(|| invalid("name is required and holds no /"))?;
        if self.load(p, kind, name).is_ok() {
            return Err(taken(format!("A {} named {name} already exists", kind.one)));
        }
        if kind.key != QUEUE.key && !b["settings"].is_object() {
            return Err(invalid("settings is required"));
        }
        self.queue_exists(p, b)?;
        let now = self.now();
        let mut record = json!({
            "name": name,
            "arn": format!("{}:{}/{name}", p.arn, kind.key),
            "type": "CUSTOM",
            "createdAt": now,
            "lastUpdated": now,
            "_tags": b["tags"].as_object().cloned().unwrap_or_default(),
        });
        if kind.key == QUEUE.key {
            record["status"] = json!("ACTIVE");
            record["pricingPlan"] = json!("ON_DEMAND");
            record["submittedJobsCount"] = json!(0);
            record["progressingJobsCount"] = json!(0);
        }
        if kind.key == TEMPLATE.key {
            record["priority"] = json!(0);
            record["queue"] = json!(format!("{}:queues/{DEFAULT_QUEUE}", p.arn));
        }
        for m in kind.members {
            if !b[*m].is_null() {
                record[*m] = b[*m].clone();
            }
        }
        self.records.put(&p.sb, &p.key(kind, name), &record)?;
        Ok(json!({ kind.one: view(&record) }))
    }

    fn update(&self, p: &Place, kind: &Kind, name: &str, b: &Value) -> Result<Value, CloudError> {
        check(kind, b)?;
        let mut record = self.load(p, kind, name)?;
        self.queue_exists(p, b)?;
        for m in kind.members {
            if !b[*m].is_null() {
                record[*m] = b[*m].clone();
            }
        }
        record["lastUpdated"] = json!(self.now());
        self.records.put(&p.sb, &p.key(kind, name), &record)?;
        Ok(json!({ kind.one: view(&record) }))
    }

    fn list(&self, p: &Place, kind: &Kind, input: &OpInput) -> Result<Value, CloudError> {
        let mut found: Vec<Value> = self
            .records
            .list(&p.sb, &p.key(kind, ""))
            .into_iter()
            .map(|(_, r)| view(&r))
            .collect();
        if kind.key == QUEUE.key
            && self
                .records
                .get(&p.sb, &p.key(kind, DEFAULT_QUEUE))
                .is_none()
        {
            found.push(Self::default_queue(p));
        }
        if let Some(category) = input.query("category") {
            found.retain(|r| r["category"] == category);
        }
        match input.query("listBy") {
            None | Some("NAME") => {
                found.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()))
            }
            Some("CREATION_DATE") => found.sort_by_key(|r| r["createdAt"].as_i64()),
            Some(other) => return Err(invalid(format!("MCLE does not list by {other}"))),
        }
        if input.query("order") == Some("DESCENDING") {
            found.reverse();
        }
        let size = match input.query("maxResults") {
            None => 20,
            Some(n) => n
                .parse()
                .ok()
                .filter(|n| (1..=20).contains(n))
                .ok_or_else(|| invalid("maxResults must be from 1 to 20"))?,
        };
        let start: usize = match input.query("nextToken") {
            None => 0,
            Some(t) => t.parse().map_err(|_| invalid("Invalid nextToken"))?,
        };
        let total = found.len();
        let page: Vec<Value> = found.into_iter().skip(start).take(size).collect();
        let end = start + page.len();
        let mut out = json!({ kind.many: page });
        if end < total {
            out["nextToken"] = json!(end.to_string());
        }
        Ok(out)
    }

    /// The record an ARN names: its key and value.
    fn tagged(&self, p: &Place, arn: &str) -> Result<(String, Value), CloudError> {
        let not_found = || missing(format!("{arn} was not found"));
        let tail = arn
            .strip_prefix(&format!("{}:", p.arn))
            .ok_or_else(not_found)?;
        let key = format!("{}/{tail}", p.prefix);
        let record = self.records.get(&p.sb, &key).ok_or_else(not_found)?;
        Ok((key, record))
    }

    fn call(&self, p: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let b = &input.body;
        let name = mcle_sdk::util::percent_decode(input.param("Name").unwrap_or_default());
        let arn = mcle_sdk::util::percent_decode(input.param("Arn").unwrap_or_default());
        let policy = format!("{}/policy", p.prefix);
        Ok(match op {
            "CreateQueue" => self.create(p, &QUEUE, b)?,
            "CreatePreset" => self.create(p, &PRESET, b)?,
            "CreateJobTemplate" => self.create(p, &TEMPLATE, b)?,
            "GetQueue" => json!({"queue": view(&self.load(p, &QUEUE, &name)?)}),
            "GetPreset" => json!({"preset": view(&self.load(p, &PRESET, &name)?)}),
            "GetJobTemplate" => json!({"jobTemplate": view(&self.load(p, &TEMPLATE, &name)?)}),
            "ListQueues" => self.list(p, &QUEUE, input)?,
            "ListPresets" => self.list(p, &PRESET, input)?,
            "ListJobTemplates" => self.list(p, &TEMPLATE, input)?,
            "UpdateQueue" => self.update(p, &QUEUE, &name, b)?,
            "UpdatePreset" => self.update(p, &PRESET, &name, b)?,
            "UpdateJobTemplate" => self.update(p, &TEMPLATE, &name, b)?,
            "DeleteQueue" | "DeletePreset" | "DeleteJobTemplate" => {
                let kind = match op {
                    "DeleteQueue" => &QUEUE,
                    "DeletePreset" => &PRESET,
                    _ => &TEMPLATE,
                };
                if self.load(p, kind, &name)?["type"] == "SYSTEM" {
                    return Err(invalid("The Default queue cannot be deleted"));
                }
                self.records.delete(&p.sb, &p.key(kind, &name));
                json!({})
            }
            "TagResource" | "UntagResource" => {
                let arn = b["arn"].as_str().map_or(arn, str::to_string);
                let (key, mut record) = self.tagged(p, &arn)?;
                let mut tags = record["_tags"].as_object().cloned().unwrap_or_default();
                if op == "TagResource" {
                    tags.extend(b["tags"].as_object().cloned().unwrap_or_default());
                } else {
                    for k in b["tagKeys"].as_array().into_iter().flatten() {
                        tags.remove(k.as_str().unwrap_or_default());
                    }
                }
                record["_tags"] = Value::Object(tags);
                self.records.put(&p.sb, &key, &record)?;
                json!({})
            }
            "ListTagsForResource" => {
                let tags = match self.tagged(p, &arn) {
                    Ok((_, record)) => record["_tags"].clone(),
                    Err(_) if arn == format!("{}:queues/{DEFAULT_QUEUE}", p.arn) => {
                        Value::Object(Map::new())
                    }
                    Err(e) => return Err(e),
                };
                json!({"resourceTags": {"arn": arn, "tags": tags}})
            }
            "PutPolicy" => {
                let mut given = Map::new();
                for m in INPUTS {
                    let v = b["policy"][m].as_str().unwrap_or("ALLOWED");
                    if !["ALLOWED", "DISALLOWED"].contains(&v) {
                        return Err(invalid(format!("{m} must be ALLOWED or DISALLOWED")));
                    }
                    given.insert(m.into(), json!(v));
                }
                let given = Value::Object(given);
                self.records.put(&p.sb, &policy, &given)?;
                json!({ "policy": given })
            }
            "GetPolicy" => {
                let stored = self.records.get(&p.sb, &policy);
                let open = json!({"httpInputs": "ALLOWED", "httpsInputs": "ALLOWED", "s3Inputs": "ALLOWED"});
                json!({ "policy": stored.unwrap_or(open) })
            }
            "DeletePolicy" => {
                self.records.delete(&p.sb, &policy);
                json!({})
            }
            other => return Err(CloudError::not_implemented("mediaconvert", other)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for MediaConvert {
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
        // The account has no endpoint of its own: everything is served here.
        if meta.name == "DescribeEndpoints" {
            let url = ctx.public_base_url.trim_end_matches('/');
            return Ok(OpOutput::json(json!({"endpoints": [{"url": url}]})));
        }
        self.call(&Place::of(ctx), meta.name, &input)
            .map(OpOutput::json)
    }
}
