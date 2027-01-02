#![forbid(unsafe_code)]

//! AWS IoT Core: the registry, certificates and policies, topic rules and jobs. Rules receive
//! what the data plane publishes over the event bus.

#[path = "../gen/mod.rs"]
pub mod gen;

mod aliases;
mod ca;
mod certs;
mod common;
mod fleet;
mod groups;
mod jobs;
mod policies;
mod rules;
mod sql;
mod things;

use common::{invalid, missing, Req, R};
use mcle_cloud_aws::targets;
use mcle_sdk::host::EventFilter;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

pub struct Iot {
    host: Host,
    things: Store<Value>,
    types: Store<Value>,
    groups: Store<Value>,
    billing: Store<Value>,
    certs: Store<Value>,
    cas: Store<Value>,
    codes: Store<Value>,
    policies: Store<Value>,
    rules: Store<Value>,
    jobs: Store<Value>,
    aliases: Store<Value>,
    templates: Store<Value>,
    indexing: Store<Value>,
    tags: Store<Value>,
    authority: Store<String>,
    /// Taken around every operation, which reads, changes and writes records.
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns| Store::new(host.state.clone(), ns);
    let service = Arc::new(Iot {
        host: host.clone(),
        things: store("iot-things"),
        types: store("iot-thing-types"),
        groups: store("iot-thing-groups"),
        billing: store("iot-billing-groups"),
        certs: store("iot-certificates"),
        cas: store("iot-ca-certificates"),
        codes: store("iot-registration-codes"),
        policies: store("iot-policies"),
        rules: store("iot-topic-rules"),
        jobs: store("iot-jobs"),
        aliases: store("iot-role-aliases"),
        templates: store("iot-job-templates"),
        indexing: store("iot-indexing"),
        tags: store("iot-tags"),
        authority: Store::new(host.state.clone(), "iot-authority"),
        lock: Mutex::new(()),
    });
    host.bus.subscribe(
        EventFilter {
            kind: Some(rules::PUBLISHED.into()),
            source_glob: None,
        },
        Arc::new(rules::Subscriber(Arc::downgrade(&service))),
    );
    service
}

impl Iot {
    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    /// The tags of `[{Key, Value}]`, stored for `arn`.
    pub(crate) fn set_tags(&self, req: &Req, arn: &str, tags: &Value) -> R<()> {
        if tags.is_null() {
            return Ok(());
        }
        let mut stored = self
            .tags
            .get(&req.ctx.sandbox, arn)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        for tag in tags
            .as_array()
            .ok_or_else(|| invalid("tags must be a list"))?
        {
            let key = tag["Key"]
                .as_str()
                .filter(|k| !k.is_empty() && k.len() <= 128)
                .ok_or_else(|| invalid("a tag needs a Key"))?;
            let value = tag["Value"].as_str().unwrap_or_default();
            stored.insert(key.to_string(), json!(value));
        }
        if stored.len() > 50 {
            return Err(invalid("a resource can have at most 50 tags"));
        }
        self.tags.put(&req.ctx.sandbox, arn, &Value::Object(stored))
    }

    pub(crate) fn drop_tags(&self, req: &Req, arn: &str) {
        self.tags.delete(&req.ctx.sandbox, arn);
    }

    /// Whether a resource of this service has `arn`.
    fn resource_exists(&self, req: &Req, arn: &str) -> bool {
        let Some(resource) = arn.strip_prefix(&req.arn("")) else {
            return false;
        };
        let Some((kind, name)) = resource.split_once('/') else {
            return false;
        };
        let store = match kind {
            "thingtype" => &self.types,
            "thinggroup" => &self.groups,
            "billinggroup" => &self.billing,
            "cacert" => &self.cas,
            "policy" => &self.policies,
            "rule" => &self.rules,
            "job" => &self.jobs,
            "rolealias" => &self.aliases,
            "jobtemplate" => &self.templates,
            _ => return false,
        };
        // A group's ARN names it alone, whatever its parents.
        store.get(&req.ctx.sandbox, &req.key(name)).is_some()
    }

    fn tag_op(&self, req: &Req, op: &str) -> R<Value> {
        let arn = req.required("resourceArn")?;
        if !self.resource_exists(req, &arn) {
            return Err(missing(format!("{arn} does not exist")));
        }
        let mut stored: Map<String, Value> = self
            .tags
            .get(&req.ctx.sandbox, &arn)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        match op {
            "ListTagsForResource" => {
                let list: Vec<Value> = stored
                    .into_iter()
                    .map(|(k, v)| json!({ "Key": k, "Value": v }))
                    .collect();
                return Ok(json!({ "tags": list }));
            }
            "TagResource" => self.set_tags(req, &arn, &req.body()["tags"])?,
            _ => {
                for key in common::strings(&req.body()["tagKeys"]) {
                    stored.remove(&key);
                }
                self.tags
                    .put(&req.ctx.sandbox, &arn, &Value::Object(stored))?;
            }
        }
        Ok(json!({}))
    }

    fn endpoint(&self, req: &Req) -> R<Value> {
        let kind = req.arg("endpointType");
        if !matches!(
            kind.as_deref(),
            None | Some("iot:Data" | "iot:Data-ATS" | "iot:CredentialProvider" | "iot:Jobs")
        ) {
            return Err(invalid("invalid endpointType"));
        }
        if kind.as_deref() == Some("iot:CredentialProvider") || kind.as_deref() == Some("iot:Jobs")
        {
            return Err(invalid(
                "MCLE serves only the data endpoint: iot:Data-ATS or iot:Data",
            ));
        }
        // The emulator itself serves the data plane.
        let base = &req.ctx.public_base_url;
        let address = base.split_once("://").map_or(base.as_str(), |(_, a)| a);
        Ok(json!({ "endpointAddress": address.trim_end_matches('/') }))
    }

    fn call(&self, req: &Req, op: &str) -> R<Value> {
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        match op {
            "DescribeEndpoint" => self.endpoint(req),
            "TagResource" | "UntagResource" | "ListTagsForResource" => self.tag_op(req, op),
            _ => self
                .things_op(req, op)
                .or_else(|| self.groups_op(req, op))
                .or_else(|| self.certs_op(req, op))
                .or_else(|| self.ca_op(req, op))
                .or_else(|| self.policies_op(req, op))
                .or_else(|| self.rules_op(req, op))
                .or_else(|| self.jobs_op(req, op))
                .or_else(|| self.fleet_op(req, op))
                .or_else(|| self.aliases_op(req, op))
                .unwrap_or_else(|| Err(CloudError::not_implemented(&req.ctx.service, &req.ctx.op))),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Iot {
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
        let req = Req::new(ctx, &input);
        // The roles are inside the payload, where no manifest can name them.
        if matches!(meta.name, "CreateTopicRule" | "ReplaceTopicRule") {
            for role in rules::roles(&input.body) {
                targets::pass_role(&self.host, ctx, &role, "iot.amazonaws.com").await?;
            }
        }
        if matches!(meta.name, "CreateRoleAlias" | "UpdateRoleAlias") {
            if let Some(role) = req.arg("roleArn") {
                targets::pass_role(&self.host, ctx, &role, "credentials.iot.amazonaws.com").await?;
            }
        }
        if matches!(meta.name, "RegisterCACertificate" | "UpdateCACertificate") {
            if let Some(role) = input.body["registrationConfig"]["roleArn"].as_str() {
                targets::pass_role(&self.host, ctx, role, "iot.amazonaws.com").await?;
            }
        }
        Ok(OpOutput::json(self.call(&req, meta.name)?))
    }
}
