#![forbid(unsafe_code)]

//! CloudTrail's control plane: trails, their selectors, logging state and tags, and event data
//! stores. No events are recorded or delivered.

#[path = "../gen/mod.rs"]
pub mod gen;

mod selectors;
mod stores;
mod trails;

use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{
    CloudAdapter, CloudError, CloudId, Host, OpId, OpInput, OpMeta, OpOutput, Principal,
    RequestContext, ResourceId, RouteTable, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

pub(crate) type Tags = BTreeMap<String, String>;

pub struct CloudTrail {
    host: Host,
    trails: Store<trails::Trail>,
    stores: Store<stores::EventDataStore>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CloudTrail {
        host: host.clone(),
        trails: Store::new(host.state.clone(), "cloudtrail-trails"),
        stores: Store::new(host.state.clone(), "cloudtrail-stores"),
        lock: Mutex::new(()),
    })
}

pub(crate) fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    error("InvalidParameterException", message)
}

pub(crate) fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// A list of `Key`/`Value` tags.
pub(crate) fn tags_of(v: &Value) -> Result<Tags, CloudError> {
    let mut out = Tags::new();
    for t in v.as_array().into_iter().flatten() {
        let key = t["Key"].as_str().unwrap_or_default();
        let value = t["Value"].as_str().unwrap_or_default();
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") || value.len() > 256 {
            return Err(error(
                "InvalidTagParameterException",
                "a tag key is 1 to 128 characters not starting with aws:, its value at most 256",
            ));
        }
        out.insert(key.into(), value.into());
    }
    Ok(out)
}

pub(crate) fn tag_list(tags: &Tags) -> Value {
    tags.iter()
        .map(|(k, v)| json!({"Key": k, "Value": v}))
        .collect()
}

impl CloudTrail {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    /// Reads something of another service as the account, to see that it exists.
    pub(crate) async fn read(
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
                service: "cloudtrail".into(),
                region,
                account,
                resource: "*".into(),
            },
            depth: 1,
        };
        targets::invoke(&self.host, who, arn, call).await
    }

    /// Runs `change` on the tags of the trail or event data store `arn` names.
    fn with_tags<T>(
        &self,
        ctx: &RequestContext,
        arn: &str,
        change: impl FnOnce(&mut Tags) -> Result<T, CloudError>,
    ) -> Result<T, CloudError> {
        let _guard = self.lock();
        let (account, region) = location(ctx);
        let prefix = format!("arn:aws:cloudtrail:{region}:{account}:");
        let missing = || {
            error(
                "ResourceNotFoundException",
                format!("The specified resource {arn} was not found."),
            )
        };
        let rest = arn.strip_prefix(&prefix).ok_or_else(|| {
            match arn.starts_with("arn:aws:cloudtrail:") {
                true => missing(),
                false => error(
                    "CloudTrailARNInvalidException",
                    format!("{arn} is not a CloudTrail ARN"),
                ),
            }
        })?;
        if let Some(name) = rest.strip_prefix("trail/") {
            let key = format!("{account}/{region}/{name}");
            let mut t = self.trails.get(&ctx.sandbox, &key).ok_or_else(missing)?;
            let out = change(&mut t.tags)?;
            self.trails.put(&ctx.sandbox, &key, &t)?;
            Ok(out)
        } else if let Some(id) = rest.strip_prefix("eventdatastore/") {
            let (key, mut s) = self.find_store(ctx, id).map_err(|_| missing())?;
            let out = change(&mut s.tags)?;
            self.stores.put(&ctx.sandbox, &key, &s)?;
            Ok(out)
        } else {
            Err(error(
                "ResourceTypeNotSupportedException",
                "MCLE has only trails and event data stores",
            ))
        }
    }

    fn add_tags(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let add = tags_of(&b["TagsList"])?;
        self.with_tags(ctx, b["ResourceId"].as_str().unwrap_or_default(), |t| {
            t.extend(add);
            match t.len() {
                0..=50 => Ok(json!({})),
                _ => Err(error(
                    "TagsLimitExceededException",
                    "a resource has at most 50 tags",
                )),
            }
        })
    }

    fn remove_tags(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        self.with_tags(ctx, b["ResourceId"].as_str().unwrap_or_default(), |t| {
            for tag in b["TagsList"].as_array().into_iter().flatten() {
                t.remove(tag["Key"].as_str().unwrap_or_default());
            }
            Ok(json!({}))
        })
    }

    fn list_tags(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let ids = b["ResourceIdList"]
            .as_array()
            .filter(|l| (1..=20).contains(&l.len()))
            .ok_or_else(|| invalid("ResourceIdList takes 1 to 20 ARNs"))?;
        let mut out = Vec::new();
        for id in ids {
            let id = id.as_str().unwrap_or_default();
            let tags = self.with_tags(ctx, id, |t| Ok(tag_list(t)))?;
            let mut entry = Map::new();
            entry.insert("ResourceId".into(), json!(id));
            entry.insert("TagsList".into(), tags);
            out.push(Value::Object(entry));
        }
        Ok(json!({ "ResourceTagList": out }))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CloudTrail {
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
            "CreateTrail" => self.create_trail(ctx, b).await,
            "UpdateTrail" => self.update_trail(ctx, b).await,
            "GetTrail" => self.get_trail(ctx, b),
            "DeleteTrail" => self.delete_trail(ctx, b),
            "DescribeTrails" => self.describe_trails(ctx, b),
            "ListTrails" => self.list_trails(ctx, b),
            "GetTrailStatus" => self.trail_status(ctx, b),
            "StartLogging" => self.set_logging(ctx, b, true),
            "StopLogging" => self.set_logging(ctx, b, false),
            "PutEventSelectors" => self.put_event_selectors(ctx, b),
            "GetEventSelectors" => self.get_event_selectors(ctx, b),
            "PutInsightSelectors" => self.put_insight_selectors(ctx, b),
            "GetInsightSelectors" => self.get_insight_selectors(ctx, b),
            "AddTags" => self.add_tags(ctx, b),
            "RemoveTags" => self.remove_tags(ctx, b),
            "ListTags" => self.list_tags(ctx, b),
            "CreateEventDataStore" => self.create_store(ctx, b),
            "GetEventDataStore" => self.get_store(ctx, b),
            "UpdateEventDataStore" => self.update_store(ctx, b),
            "DeleteEventDataStore" => self.delete_store(ctx, b),
            "RestoreEventDataStore" => self.restore_store(ctx, b),
            "ListEventDataStores" => self.list_stores(ctx, b),
            "StartEventDataStoreIngestion" => self.set_ingestion(ctx, b, true),
            "StopEventDataStoreIngestion" => self.set_ingestion(ctx, b, false),
            name => Err(CloudError::not_implemented("cloudtrail", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}
