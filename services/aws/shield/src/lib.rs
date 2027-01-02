#![forbid(unsafe_code)]

//! Shield Advanced as a record of what would be protected: the subscription, protections and
//! tags. There is no traffic to protect and no attack is ever detected.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const YEAR: i64 = 365 * 24 * 60 * 60;

pub struct Shield {
    host: Host,
    subscriptions: Store<Value>,
    /// Protections by `account/id`: `{"protection": …, "tags": […]}`.
    protections: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Shield {
        host: host.clone(),
        subscriptions: Store::new(host.state.clone(), "shield-subscriptions"),
        protections: Store::new(host.state.clone(), "shield-protections"),
        lock: Mutex::new(()),
    })
}

fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn invalid(message: impl Into<String>) -> CloudError {
    fail("InvalidParameterException", message)
}

fn missing(message: impl Into<String>) -> CloudError {
    fail("ResourceNotFoundException", message)
}

/// The kind of resource an ARN names, among those Shield Advanced protects.
fn kind_of(arn: &str) -> Option<&'static str> {
    let mut parts = arn.splitn(6, ':');
    let (service, resource) = (parts.nth(2)?, parts.nth(2)?);
    Some(match service {
        "cloudfront" if resource.starts_with("distribution/") => "CLOUDFRONT_DISTRIBUTION",
        "route53" if resource.starts_with("hostedzone/") => "ROUTE_53_HOSTED_ZONE",
        "ec2" if resource.starts_with("eip-allocation/") => "ELASTIC_IP_ALLOCATION",
        "elasticloadbalancing" if resource.starts_with("loadbalancer/app/") => {
            "APPLICATION_LOAD_BALANCER"
        }
        "elasticloadbalancing"
            if resource.starts_with("loadbalancer/")
                && !resource.starts_with("loadbalancer/net/")
                && !resource.starts_with("loadbalancer/gwy/") =>
        {
            "CLASSIC_LOAD_BALANCER"
        }
        "globalaccelerator" if resource.starts_with("accelerator/") => "GLOBAL_ACCELERATOR",
        _ => return None,
    })
}

fn add_tags(tags: &mut Vec<Value>, add: &Value) -> Result<(), CloudError> {
    for t in add.as_array().into_iter().flatten() {
        let key = t["Key"].as_str().unwrap_or_default();
        if key.is_empty() || key.starts_with("aws:") {
            return Err(invalid("Invalid tag key"));
        }
        tags.retain(|have| have["Key"] != key);
        tags.push(t.clone());
    }
    if tags.len() > 200 {
        return Err(invalid("at most 200 tags"));
    }
    Ok(())
}

impl Shield {
    fn subscription(&self, ctx: &RequestContext, account: &str) -> Result<Value, CloudError> {
        self.subscriptions
            .get(&ctx.sandbox, account)
            .ok_or_else(|| missing("The subscription does not exist"))
    }

    fn all(&self, ctx: &RequestContext, account: &str) -> Vec<Value> {
        self.protections
            .list(&ctx.sandbox, &format!("{account}/"))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    /// A protection named by `ProtectionId` or `ResourceArn`.
    fn protection(
        &self,
        ctx: &RequestContext,
        account: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let (id, arn) = (body["ProtectionId"].as_str(), body["ResourceArn"].as_str());
        if id.is_some() == arn.is_some() {
            return Err(invalid("give ProtectionId or ResourceArn"));
        }
        self.all(ctx, account)
            .into_iter()
            .find(|r| {
                let p = &r["protection"];
                id.is_some_and(|id| p["Id"] == id) || arn.is_some_and(|a| p["ResourceArn"] == a)
            })
            .ok_or_else(|| missing("The referenced protection does not exist"))
    }

    fn save(&self, ctx: &RequestContext, account: &str, record: &Value) -> Result<(), CloudError> {
        let id = record["protection"]["Id"].as_str().unwrap_or_default();
        self.protections
            .put(&ctx.sandbox, &format!("{account}/{id}"), record)?;
        Ok(())
    }

    fn run(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let account = match &ctx.scope {
            Scope::Aws { account, .. } => account.clone(),
            _ => "000000000000".into(),
        };
        let now = self.host.clock.now().unix_timestamp();
        Ok(match op {
            "CreateSubscription" => {
                if self.subscription(ctx, &account).is_ok() {
                    return Err(fail(
                        "ResourceAlreadyExistsException",
                        "the subscription already exists",
                    ));
                }
                let record = json!({ "StartTime": now, "AutoRenew": "ENABLED" });
                self.subscriptions.put(&ctx.sandbox, &account, &record)?;
                json!({})
            }
            "UpdateSubscription" => {
                let mut record = self.subscription(ctx, &account)?;
                if let Some(renew) = body["AutoRenew"].as_str() {
                    if !["ENABLED", "DISABLED"].contains(&renew) {
                        return Err(invalid("AutoRenew is ENABLED or DISABLED"));
                    }
                    record["AutoRenew"] = json!(renew);
                }
                self.subscriptions.put(&ctx.sandbox, &account, &record)?;
                json!({})
            }
            "DescribeSubscription" => {
                let record = self.subscription(ctx, &account)?;
                let start = record["StartTime"].as_i64().unwrap_or(now);
                json!({ "Subscription": {
                    "StartTime": start,
                    "EndTime": start + YEAR,
                    "TimeCommitmentInSeconds": YEAR,
                    "AutoRenew": record["AutoRenew"],
                    "SubscriptionArn":
                        format!("arn:aws:shield::{account}:subscription/{account}"),
                    "SubscriptionLimits": {
                        "ProtectionLimits": { "ProtectedResourceTypeLimits": [] },
                        "ProtectionGroupLimits": {
                            "MaxProtectionGroups": 100,
                            "PatternTypeLimits": {
                                "ArbitraryPatternLimits": { "MaxMembers": 10000 },
                            },
                        },
                    },
                }})
            }
            "GetSubscriptionState" => {
                let state = match self.subscription(ctx, &account) {
                    Ok(_) => "ACTIVE",
                    Err(_) => "INACTIVE",
                };
                json!({ "SubscriptionState": state })
            }
            "CreateProtection" => {
                self.subscription(ctx, &account)?;
                let name = body["Name"]
                    .as_str()
                    .filter(|n| !n.is_empty() && n.len() <= 128)
                    .ok_or_else(|| invalid("Invalid Name"))?;
                let arn = body["ResourceArn"].as_str().unwrap_or_default();
                if kind_of(arn).is_none() {
                    return Err(fail(
                        "InvalidResourceException",
                        format!("Shield Advanced cannot protect {arn}"),
                    ));
                }
                if self
                    .all(ctx, &account)
                    .iter()
                    .any(|r| r["protection"]["ResourceArn"] == arn)
                {
                    return Err(fail(
                        "ResourceAlreadyExistsException",
                        "the resource is already protected",
                    ));
                }
                let id = self.host.ids.uuid().to_string();
                let mut tags = Vec::new();
                add_tags(&mut tags, &body["Tags"])?;
                let record = json!({
                    "protection": {
                        "Id": id,
                        "Name": name,
                        "ResourceArn": arn,
                        "ProtectionArn": format!("arn:aws:shield::{account}:protection/{id}"),
                    },
                    "tags": tags,
                });
                self.save(ctx, &account, &record)?;
                json!({ "ProtectionId": id })
            }
            "DescribeProtection" => {
                json!({ "Protection": self.protection(ctx, &account, body)?["protection"] })
            }
            "ListProtections" => {
                let wanted = |filter: &str, value: &str| {
                    body["InclusionFilters"][filter]
                        .as_array()
                        .is_none_or(|f| f.iter().any(|v| v == value))
                };
                let items: Vec<Value> = self
                    .all(ctx, &account)
                    .into_iter()
                    .map(|r| r["protection"].clone())
                    .filter(|p| {
                        let arn = p["ResourceArn"].as_str().unwrap_or_default();
                        wanted("ResourceArns", arn)
                            && wanted("ProtectionNames", p["Name"].as_str().unwrap_or_default())
                            && wanted("ResourceTypes", kind_of(arn).unwrap_or_default())
                    })
                    .collect();
                let from = match body["NextToken"].as_str() {
                    None => 0,
                    Some(t) => t
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n <= items.len())
                        .ok_or_else(|| {
                            fail("InvalidPaginationTokenException", "Invalid NextToken")
                        })?,
                };
                let size = body["MaxResults"]
                    .as_u64()
                    .map_or(100, |n| (n as usize).clamp(1, 10000));
                let total = items.len();
                let page: Vec<Value> = items.into_iter().skip(from).take(size).collect();
                let mut out = json!({ "Protections": page });
                if from + size < total {
                    out["NextToken"] = json!((from + size).to_string());
                }
                out
            }
            "DeleteProtection" => {
                let id = body["ProtectionId"].as_str().unwrap_or_default();
                let record = self.protection(ctx, &account, &json!({ "ProtectionId": id }))?;
                let id = record["protection"]["Id"].as_str().unwrap_or_default();
                self.protections
                    .delete(&ctx.sandbox, &format!("{account}/{id}"));
                json!({})
            }
            "EnableApplicationLayerAutomaticResponse"
            | "UpdateApplicationLayerAutomaticResponse"
            | "DisableApplicationLayerAutomaticResponse" => {
                let arn = body["ResourceArn"].as_str().unwrap_or_default();
                let mut record = self.protection(ctx, &account, &json!({ "ResourceArn": arn }))?;
                if !matches!(
                    kind_of(arn),
                    Some("CLOUDFRONT_DISTRIBUTION" | "APPLICATION_LOAD_BALANCER")
                ) {
                    return Err(fail(
                        "InvalidOperationException",
                        "automatic response is for CloudFront and application load balancers",
                    ));
                }
                let configuration = "ApplicationLayerAutomaticResponseConfiguration";
                let enabled = !record["protection"][configuration].is_null();
                if op.starts_with("Disable") {
                    if let Some(p) = record["protection"].as_object_mut() {
                        p.remove(configuration);
                    }
                } else {
                    let action = &body["Action"];
                    if action["Block"].is_object() == action["Count"].is_object() {
                        return Err(invalid("Action is Block or Count"));
                    }
                    if op.starts_with("Update") && !enabled {
                        return Err(fail(
                            "InvalidOperationException",
                            "automatic response is not enabled",
                        ));
                    }
                    record["protection"][configuration] =
                        json!({ "Status": "ENABLED", "Action": action });
                }
                self.save(ctx, &account, &record)?;
                json!({})
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let arn = body["ResourceARN"]
                    .as_str()
                    .ok_or_else(|| invalid("ResourceARN is required"))?
                    // A client that never learned its account leaves it out of the ARN.
                    .replacen(":::", &format!("::{account}:"), 1);
                let mut record = self
                    .all(ctx, &account)
                    .into_iter()
                    .find(|r| r["protection"]["ProtectionArn"] == arn.as_str())
                    .ok_or_else(|| missing(format!("No resource {arn}")))?;
                let mut tags = record["tags"].as_array().cloned().unwrap_or_default();
                match op {
                    "ListTagsForResource" => return Ok(json!({ "Tags": tags })),
                    "TagResource" => add_tags(&mut tags, &body["Tags"])?,
                    _ => {
                        let keys = body["TagKeys"]
                            .as_array()
                            .ok_or_else(|| invalid("TagKeys is required"))?;
                        tags.retain(|t| !keys.contains(&t["Key"]));
                    }
                }
                record["tags"] = json!(tags);
                self.save(ctx, &account, &record)?;
                json!({})
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Shield {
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
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(ctx, meta.name, &input.body).map(OpOutput::json)
    }
}
