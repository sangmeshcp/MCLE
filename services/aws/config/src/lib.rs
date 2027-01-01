#![forbid(unsafe_code)]

//! AWS Config's control plane, custom-resource configuration items, and compliance from custom
//! Lambda rules. MCLE's own resources are not recorded.

#[path = "../gen/mod.rs"]
pub mod gen;

mod aggregators;
mod recorder;
mod resources;
mod rules;

use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{
    CloudAdapter, CloudError, CloudId, Host, OpId, OpInput, OpMeta, OpOutput, Principal,
    RequestContext, ResourceId, RouteTable, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

pub(crate) type Tags = BTreeMap<String, String>;

/// What is kept of one recorder, channel, rule, aggregator and so on.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Record {
    /// As the describe operations report it.
    pub view: Value,
    #[serde(default)]
    pub tags: Tags,
    /// What is kept beside it and not reported with it.
    #[serde(default)]
    pub extra: Value,
}

pub struct Config {
    host: Host,
    store: Store<Record>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Config {
        host: host.clone(),
        store: Store::new(host.state.clone(), "config"),
        lock: Mutex::new(()),
    })
}

pub(crate) fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    error("ValidationException", message)
}

pub(crate) fn bad_value(message: impl Into<String>) -> CloudError {
    error("InvalidParameterValueException", message)
}

pub(crate) fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub(crate) fn tags_of(v: &Value) -> Result<Tags, CloudError> {
    let mut out = Tags::new();
    for t in v.as_array().into_iter().flatten() {
        let key = text(&t["Key"]);
        let value = text(&t["Value"]);
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") || value.len() > 256 {
            return Err(invalid(
                "a tag key is 1 to 128 characters not starting with aws:, its value at most 256",
            ));
        }
        out.insert(key.into(), value.into());
    }
    Ok(out)
}

/// A page of `items`, sorted by key, after the key `token` and the token for the next one.
pub(crate) fn page<T>(
    items: Vec<(String, T)>,
    limit: &Value,
    token: &Value,
    most: u64,
) -> Result<(Vec<T>, Option<String>), CloudError> {
    let size = match limit.as_u64() {
        None | Some(0) => most,
        Some(n) if n <= most => n,
        Some(_) => return Err(error("InvalidLimitException", "the limit is too high")),
    };
    let after = text(token);
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size as usize) {
        last = Some(k);
        out.push(v);
    }
    let next = rest.next().and(last);
    Ok((out, next))
}

impl Config {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    /// The state key of `name` among the records of `kind` in the request's account and region.
    pub(crate) fn key(ctx: &RequestContext, kind: &str, name: &str) -> String {
        let (account, region) = location(ctx);
        format!("{account}/{region}/{kind}/{name}")
    }

    pub(crate) fn get(&self, ctx: &RequestContext, kind: &str, name: &str) -> Option<Record> {
        self.store.get(&ctx.sandbox, &Self::key(ctx, kind, name))
    }

    pub(crate) fn put(
        &self,
        ctx: &RequestContext,
        kind: &str,
        name: &str,
        r: &Record,
    ) -> Result<(), CloudError> {
        self.store.put(&ctx.sandbox, &Self::key(ctx, kind, name), r)
    }

    pub(crate) fn delete(&self, ctx: &RequestContext, kind: &str, name: &str) -> Option<Record> {
        self.store.delete(&ctx.sandbox, &Self::key(ctx, kind, name))
    }

    /// The records of `kind`, by name.
    pub(crate) fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<(String, Record)> {
        let prefix = Self::key(ctx, kind, "");
        self.store
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, r)| (k[prefix.len()..].to_string(), r))
            .collect()
    }

    /// Calls another service as the account.
    pub(crate) async fn call(
        &self,
        ctx: &RequestContext,
        arn: &str,
        call: Call,
    ) -> Result<OpOutput, CloudError> {
        let (account, region) = location(ctx);
        let principal = Principal {
            cloud: Some(CloudId::AWS),
            id: format!("arn:aws:iam::{account}:root"),
            kind: "root".into(),
            access_key: None,
            account: Some(account.clone()),
            region: Some(region.clone()),
            claims: Value::Null,
        };
        let who = As {
            sandbox: &ctx.sandbox,
            principal,
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "config".into(),
                region,
                account,
                resource: "*".into(),
            },
            depth: 1,
        };
        targets::invoke(&self.host, who, arn, call).await
    }

    /// The taggable record with this ARN.
    fn by_arn(
        &self,
        ctx: &RequestContext,
        arn: &str,
    ) -> Result<(&str, String, Record), CloudError> {
        for (kind, member) in [
            ("recorder", "arn"),
            ("rule", "ConfigRuleArn"),
            ("aggregator", "ConfigurationAggregatorArn"),
            ("authorization", "AggregationAuthorizationArn"),
        ] {
            if let Some((name, r)) = self
                .all(ctx, kind)
                .into_iter()
                .find(|(_, r)| r.view[member] == arn)
            {
                return Ok((kind, name, r));
            }
        }
        Err(error(
            "ResourceNotFoundException",
            format!("The resource {arn} does not exist"),
        ))
    }

    fn tagging(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (kind, name, mut r) = self.by_arn(ctx, text(&b["ResourceArn"]))?;
        if op == "ListTagsForResource" {
            let tags: Vec<(String, Value)> = r
                .tags
                .iter()
                .map(|(k, v)| (k.clone(), json!({"Key": k, "Value": v})))
                .collect();
            let (tags, next) = page(tags, &b["Limit"], &b["NextToken"], 100)?;
            let mut out = json!({ "Tags": tags });
            if let Some(n) = next {
                out["NextToken"] = json!(n);
            }
            return Ok(out);
        }
        if op == "TagResource" {
            r.tags.extend(tags_of(&b["Tags"])?);
            if r.tags.len() > 50 {
                return Err(error("TooManyTagsException", "at most 50 tags"));
            }
        } else {
            for k in b["TagKeys"].as_array().into_iter().flatten() {
                r.tags.remove(text(k));
            }
        }
        self.put(ctx, kind, &name, &r)?;
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Config {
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
        let b = &input.body;
        let out = match meta.name {
            "PutConfigurationRecorder" => self.put_recorder(ctx, b).await,
            "DescribeConfigurationRecorders" => self.describe_recorders(ctx, b),
            "DescribeConfigurationRecorderStatus" => self.recorder_status(ctx, b),
            "StartConfigurationRecorder" => self.set_recording(ctx, b, true),
            "StopConfigurationRecorder" => self.set_recording(ctx, b, false),
            "DeleteConfigurationRecorder" => self.delete_recorder(ctx, b),
            "PutDeliveryChannel" => self.put_channel(ctx, b).await,
            "DescribeDeliveryChannels" => self.describe_channels(ctx, b),
            "DeleteDeliveryChannel" => self.delete_channel(ctx, b),
            "PutRetentionConfiguration" => self.put_retention(ctx, b),
            "DescribeRetentionConfigurations" => self.describe_retention(ctx, b),
            "DeleteRetentionConfiguration" => self.delete_retention(ctx, b),
            "PutConfigRule" => self.put_rule(ctx, b).await,
            "DescribeConfigRules" => self.describe_rules(ctx, b),
            "DeleteConfigRule" => self.delete_rule(ctx, b),
            "StartConfigRulesEvaluation" => self.evaluate_rules(ctx, b).await,
            "PutEvaluations" => self.put_evaluations(ctx, b),
            "DescribeComplianceByConfigRule" => self.compliance_by_rule(ctx, b),
            "GetComplianceDetailsByConfigRule" => self.compliance_details(ctx, b),
            "PutConfigurationAggregator" => self.put_aggregator(ctx, b),
            "DescribeConfigurationAggregators" => self.describe_aggregators(ctx, b),
            "DeleteConfigurationAggregator" => self.delete_aggregator(ctx, b),
            "PutAggregationAuthorization" => self.put_authorization(ctx, b),
            "DescribeAggregationAuthorizations" => self.describe_authorizations(ctx, b),
            "DeleteAggregationAuthorization" => self.delete_authorization(ctx, b),
            "PutResourceConfig" => self.put_resource(ctx, b),
            "DeleteResourceConfig" => self.delete_resource(ctx, b),
            "GetResourceConfigHistory" => self.resource_history(ctx, b),
            "ListDiscoveredResources" => self.list_discovered(ctx, b),
            "BatchGetResourceConfig" => self.batch_get(ctx, b),
            name @ ("TagResource" | "UntagResource" | "ListTagsForResource") => {
                self.tagging(ctx, name, b)
            }
            name => Err(CloudError::not_implemented("config", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}
