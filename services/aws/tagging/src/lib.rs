#![forbid(unsafe_code)]

//! The Resource Groups Tagging API over the tags services already keep. It stores nothing.

#[path = "../gen/mod.rs"]
pub mod gen;

mod services;

use mcle_cloud_aws::targets;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use services::{Calls, Tags, SERVICES};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub struct Tagging {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Tagging { host: host.clone() })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameterException")
}

fn strings(v: &Value, what: &str, max: usize) -> Result<Vec<String>, CloudError> {
    let list = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if list.len() > max {
        return Err(invalid(format!("{what} takes at most {max} values")));
    }
    list.iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid(format!("{what} must hold strings")))
        })
        .collect()
}

/// Whether `arn` is of the type a filter names: `service` or `service:kind`.
fn of_type(arn: &str, filter: &str) -> bool {
    let service = arn.split(':').nth(2).unwrap_or_default();
    let resource = arn.splitn(6, ':').nth(5).unwrap_or_default();
    match filter.split_once(':') {
        None => service == filter,
        Some((s, kind)) => service == s && resource.split(['/', ':']).next() == Some(kind),
    }
}

impl Tagging {
    /// Tagged resources of the given services, ordered by ARN.
    async fn all(
        &self,
        ctx: &RequestContext,
        services: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, Tags>, CloudError> {
        let calls = Calls {
            host: &self.host,
            ctx,
        };
        let mut out = BTreeMap::new();
        for service in services {
            for (arn, tags) in calls.list(service).await? {
                if !tags.is_empty() {
                    out.insert(arn, tags);
                }
            }
        }
        Ok(out)
    }

    async fn get_resources(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let types = strings(&b["ResourceTypeFilters"], "ResourceTypeFilters", 100)?;
        let arns = strings(&b["ResourceARNList"], "ResourceARNList", 100)?;
        let filters = b["TagFilters"].as_array().cloned().unwrap_or_default();
        if filters.len() > 50 {
            return Err(invalid("TagFilters takes at most 50 filters"));
        }
        if !arns.is_empty() && (!types.is_empty() || !filters.is_empty()) {
            return Err(invalid("ResourceARNList cannot be combined with filters"));
        }
        for flag in ["IncludeComplianceDetails", "ExcludeCompliantResources"] {
            if b[flag] == true {
                return Err(invalid("MCLE does not model tag policies"));
            }
        }
        let filters = filters
            .iter()
            .map(|f| {
                let key = f["Key"]
                    .as_str()
                    .ok_or_else(|| invalid("a tag filter needs a Key"))?;
                Ok((key.to_string(), strings(&f["Values"], "Values", 20)?))
            })
            .collect::<Result<Vec<_>, CloudError>>()?;
        let limit = match &b["ResourcesPerPage"] {
            Value::Null => 50,
            v => v
                .as_u64()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| invalid("ResourcesPerPage must be between 1 and 100"))?
                as usize,
        };
        let wanted: Vec<&str> = types
            .iter()
            .map(|t| t.split(':').next().unwrap_or_default())
            .chain(arns.iter().map(|a| a.split(':').nth(2).unwrap_or_default()))
            .collect();
        let mut chosen = BTreeSet::new();
        for service in &wanted {
            let known = SERVICES
                .iter()
                .find(|s| *s == service)
                .ok_or_else(|| invalid(format!("MCLE does not list {service} resources")))?;
            chosen.insert(*known);
        }
        if wanted.is_empty() {
            chosen.extend(SERVICES);
        }
        let after = b["PaginationToken"].as_str().unwrap_or_default();
        let mut found = self
            .all(ctx, &chosen)
            .await?
            .into_iter()
            .filter(|(arn, tags)| {
                arn.as_str() > after
                    && (arns.is_empty() || arns.contains(arn))
                    && (types.is_empty() || types.iter().any(|t| of_type(arn, t)))
                    && filters.iter().all(|(key, values)| {
                        tags.get(key)
                            .is_some_and(|v| values.is_empty() || values.contains(v))
                    })
            });
        let page: Vec<(String, Tags)> = found.by_ref().take(limit).collect();
        let next = match found.next() {
            Some(_) => page.last().map(|p| p.0.clone()).unwrap_or_default(),
            None => String::new(),
        };
        let list: Vec<Value> = page
            .into_iter()
            .map(|(arn, tags)| {
                let tags: Vec<Value> = tags
                    .into_iter()
                    .map(|(k, v)| json!({"Key": k, "Value": v}))
                    .collect();
                json!({"ResourceARN": arn, "Tags": tags})
            })
            .collect();
        Ok(json!({"PaginationToken": next, "ResourceTagMappingList": list}))
    }

    /// The keys in use, or the values of one key.
    async fn keys_or_values(
        &self,
        ctx: &RequestContext,
        key: Option<&str>,
    ) -> Result<Value, CloudError> {
        let all = self.all(ctx, &SERVICES.into_iter().collect()).await?;
        let found: BTreeSet<&str> = all
            .values()
            .flat_map(|tags| {
                tags.iter().filter_map(move |(k, v)| match key {
                    Some(wanted) => (k == wanted).then_some(v.as_str()),
                    None => Some(k.as_str()),
                })
            })
            .collect();
        let member = if key.is_some() {
            "TagValues"
        } else {
            "TagKeys"
        };
        Ok(json!({"PaginationToken": "", member: found}))
    }

    async fn change(
        &self,
        ctx: &RequestContext,
        b: &Value,
        add: bool,
    ) -> Result<Value, CloudError> {
        let arns = strings(&b["ResourceARNList"], "ResourceARNList", 20)?;
        if arns.is_empty() {
            return Err(invalid("ResourceARNList is required"));
        }
        let mut tags = Tags::new();
        let mut keys = Vec::new();
        if add {
            for (k, v) in b["Tags"].as_object().into_iter().flatten() {
                let v = v
                    .as_str()
                    .filter(|v| v.len() <= 256)
                    .ok_or_else(|| invalid("a tag value is at most 256 characters"))?;
                tags.insert(k.clone(), v.to_string());
            }
        } else {
            keys = strings(&b["TagKeys"], "TagKeys", 50)?;
        }
        let names: Vec<&String> = tags.keys().chain(keys.iter()).collect();
        if names.is_empty()
            || names.len() > 50
            || names
                .iter()
                .any(|k| k.is_empty() || k.len() > 128 || k.starts_with("aws:"))
        {
            return Err(invalid(
                "give 1 to 50 tag keys of at most 128 characters, not starting with aws:",
            ));
        }
        let calls = Calls {
            host: &self.host,
            ctx,
        };
        let mut failed = Map::new();
        for arn in &arns {
            if let Err(e) = calls.change(arn, &tags, &keys).await {
                let (code, message) = targets::error_text(&e);
                let status = match e.details.get("iamDenied") {
                    Some(_) => 403,
                    None => e.kind.http_status(),
                };
                failed.insert(
                    arn.clone(),
                    json!({"StatusCode": status, "ErrorCode": code, "ErrorMessage": message}),
                );
            }
        }
        Ok(json!({"FailedResourcesMap": failed}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Tagging {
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
            "GetResources" => self.get_resources(ctx, b).await,
            "GetTagKeys" => self.keys_or_values(ctx, None).await,
            "GetTagValues" => match b["Key"].as_str() {
                Some(key) => self.keys_or_values(ctx, Some(key)).await,
                None => Err(invalid("Key is required")),
            },
            "TagResources" => self.change(ctx, b, true).await,
            "UntagResources" => self.change(ctx, b, false).await,
            name => Err(CloudError::not_implemented("tagging", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}
