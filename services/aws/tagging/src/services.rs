//! How each service lists its resources and their tags, and how it sets them, all through the
//! service's own operations.

use mcle_cloud_aws::targets;
use mcle_sdk::{
    Body, CallTarget, CloudError, CloudId, Host, InternalCall, Principal, RequestContext,
    ResourceId, Scope,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(crate) type Tags = BTreeMap<String, String>;

/// The services covered, by the service name of their ARNs.
pub(crate) const SERVICES: [&str; 15] = [
    "dynamodb",
    "events",
    "firehose",
    "kafka",
    "kinesis",
    "kms",
    "lambda",
    "logs",
    "pipes",
    "s3",
    "scheduler",
    "secretsmanager",
    "sns",
    "sqs",
    "states",
];

/// The most resources one request looks at.
const MAX_SCAN: usize = 10_000;

pub(crate) struct Calls<'a> {
    pub host: &'a Host,
    pub ctx: &'a RequestContext,
}

pub(crate) struct Request {
    service: &'static str,
    op: &'static str,
    path: Vec<(&'static str, String)>,
    query: Vec<(String, String)>,
    body: Value,
}

fn request(service: &'static str, op: &'static str, body: Value) -> Request {
    Request {
        service,
        op,
        path: Vec::new(),
        query: Vec::new(),
        body,
    }
}

impl Request {
    fn path(mut self, name: &'static str, value: &str) -> Self {
        self.path.push((name, value.to_string()));
        self
    }

    fn query(mut self, name: &str, values: &[String]) -> Self {
        self.query
            .extend(values.iter().map(|v| (name.to_string(), v.clone())));
        self
    }
}

/// Services look a resource up by its name in the request's scope, so an ARN has to be exactly
/// the one a resource there has.
fn check_names_one_here(arn: &str, scope: &Scope) -> Result<(), CloudError> {
    let parts: Vec<&str> = arn.splitn(6, ':').collect();
    let &["arn", partition, service, region, account, resource] = parts.as_slice() else {
        return Err(refused(format!("{arn} is not an ARN")));
    };
    if !SERVICES.contains(&service) {
        return Err(refused(format!("MCLE cannot tag {service} resources")));
    }
    let here = match scope {
        Scope::Aws {
            account: a,
            region: r,
        } => match service {
            "s3" => account.is_empty() && region.is_empty(),
            _ => account == a && region == r,
        },
        _ => false,
    };
    if partition != "aws" || !here {
        return Err(refused(format!(
            "{arn} is not in the account and region of this request"
        )));
    }
    let name = |n: &str| !n.is_empty() && !n.contains(['/', ':']);
    let path = |n: &str| !n.is_empty() && !n.contains(':');
    let after = |prefix: &str| resource.strip_prefix(prefix).unwrap_or_default();
    let shaped = match service {
        "dynamodb" => name(after("table/")),
        "events" => name(after("rule/")),
        "firehose" => name(after("deliverystream/")),
        "kafka" => after("cluster/")
            .split_once('/')
            .is_some_and(|(cluster, id)| name(cluster) && name(id)),
        "kinesis" => name(after("stream/")),
        "kms" => name(after("key/")),
        "lambda" => name(after("function:")),
        "logs" => path(after("log-group:")),
        "pipes" => name(after("pipe/")),
        "scheduler" => name(after("schedule-group/")),
        "secretsmanager" => path(after("secret:")),
        "states" => name(after("stateMachine:")),
        _ => name(resource),
    };
    match shaped {
        true => Ok(()),
        false => Err(refused(format!("{arn} does not name a {service} resource"))),
    }
}

fn refused(message: String) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameterException")
}

/// An answer as JSON. S3 answers in XML, and query-protocol services wrap their result as
/// their XML does.
fn answer(body: &Body) -> Value {
    let mut v = match body {
        Body::Json(v) => v.clone(),
        Body::Text { data, .. } => serde_json::from_str(data)
            .or_else(|_| mcle_cloud_aws::xml::parse(data.as_bytes()))
            .unwrap_or(Value::Null),
        Body::Bytes { data, .. } => serde_json::from_slice(data).unwrap_or(Value::Null),
        Body::Empty => Value::Null,
    };
    let wrapped = v
        .as_object()
        .is_some_and(|o| o.len() == 1 && o.keys().all(|k| k.ends_with("Response")));
    if wrapped {
        let response = v.as_object_mut().and_then(|o| o.values_mut().next());
        let result = response
            .and_then(Value::as_object_mut)
            .and_then(|o| o.iter_mut().find(|(k, _)| k.ends_with("Result")));
        if let Some((_, result)) = result {
            return result.take();
        }
    }
    v
}

fn items(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Null => Vec::new(),
        Value::Object(o) if o.len() == 1 && o.contains_key("member") => items(&o["member"]),
        Value::String(s) if s.is_empty() => Vec::new(),
        one => vec![one.clone()],
    }
}

/// Tags from a list of pairs under the given member names, or from a map.
fn tags(v: &Value, key: &str, value: &str) -> Tags {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    match v {
        Value::Object(map) if !map.contains_key(key) && !map.contains_key("member") => {
            map.iter().map(|(k, v)| (k.clone(), text(v))).collect()
        }
        other => items(other)
            .iter()
            .filter_map(|t| Some((t[key].as_str()?.to_string(), text(&t[value]))))
            .collect(),
    }
}

fn pairs(tags: &Tags, key: &str, value: &str) -> Value {
    tags.iter()
        .map(|(k, v)| {
            let mut pair = Map::new();
            pair.insert(key.into(), json!(k));
            pair.insert(value.into(), json!(v));
            Value::Object(pair)
        })
        .collect()
}

impl Calls<'_> {
    /// The account itself: tag reads are allowed by `tag:GetResources` alone.
    fn root(&self) -> Principal {
        let (account, region) = match &self.ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Principal {
            cloud: Some(CloudId::AWS),
            id: format!("arn:aws:iam::{account}:root"),
            kind: "root".into(),
            access_key: None,
            account: Some(account),
            region: Some(region),
            claims: Value::Null,
        }
    }

    async fn call(&self, principal: Principal, r: Request) -> Result<Value, CloudError> {
        let out = self
            .host
            .invoker()?
            .call(InternalCall {
                cloud: CloudId::AWS,
                target: CallTarget::Op {
                    service: r.service.into(),
                    op: r.op.into(),
                    path_params: r.path.into_iter().map(|(k, v)| (k.into(), v)).collect(),
                },
                sandbox: self.ctx.sandbox.clone(),
                principal,
                scope: self.ctx.scope.clone(),
                query: r.query,
                headers: Vec::new(),
                body: r.body,
                raw: Default::default(),
                origin: ResourceId::Arn {
                    partition: "aws".into(),
                    service: "tag".into(),
                    region: String::new(),
                    account: String::new(),
                    resource: "*".into(),
                },
                depth: 1,
            })
            .await?;
        Ok(answer(&out.body))
    }

    async fn read(&self, r: Request) -> Result<Value, CloudError> {
        self.call(self.root(), r).await
    }

    /// Every resource of one service in the request's account and region, with its tags.
    pub async fn list(&self, service: &str) -> Result<Vec<(String, Tags)>, CloudError> {
        let principal = self.root();
        let account = principal.account.unwrap_or_default();
        let region = principal.region.unwrap_or_default();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let mut out = Vec::new();
        macro_rules! each {
            ($list:expr, $name:ident => $arn:expr, $tags:expr) => {
                for $name in items(&$list).into_iter().take(MAX_SCAN) {
                    let arn: String = $arn;
                    out.push((arn, $tags));
                }
            };
        }
        match service {
            "s3" => {
                let l = self.read(request("s3", "ListBuckets", Value::Null)).await?;
                let buckets = items(&l["ListAllMyBucketsResult"]["Buckets"]["Bucket"]);
                for b in buckets.into_iter().take(MAX_SCAN) {
                    let name = text(&b["Name"]);
                    let found = self.bucket_tags(&name, self.root()).await?;
                    out.push((format!("arn:aws:s3:::{name}"), found));
                }
            }
            "sqs" => {
                let l = self.read(request("sqs", "ListQueues", json!({}))).await?;
                for url in items(&l["QueueUrls"]).into_iter().take(MAX_SCAN) {
                    let url = text(&url);
                    let name = url.rsplit('/').next().unwrap_or_default();
                    let t = self
                        .read(request("sqs", "ListQueueTags", json!({"QueueUrl": url})))
                        .await?;
                    let arn = format!("arn:aws:sqs:{region}:{account}:{name}");
                    out.push((arn, tags(&t["Tags"], "Key", "Value")));
                }
            }
            "sns" => {
                let l = self.read(request("sns", "ListTopics", json!({}))).await?;
                each!(l["Topics"], t => text(&t["TopicArn"]), {
                    let r = request("sns", "ListTagsForResource", json!({"ResourceArn": t["TopicArn"]}));
                    tags(&self.read(r).await?["Tags"], "Key", "Value")
                });
            }
            "lambda" => {
                let l = self
                    .read(request("lambda", "ListFunctions", Value::Null))
                    .await?;
                each!(l["Functions"], f => text(&f["FunctionArn"]), {
                    let r = request("lambda", "ListTags", Value::Null)
                        .path("Resource", &text(&f["FunctionArn"]));
                    tags(&self.read(r).await?["Tags"], "Key", "Value")
                });
            }
            "dynamodb" => {
                let l = self
                    .read(request("dynamodb", "ListTables", json!({})))
                    .await?;
                each!(l["TableNames"], n => format!("arn:aws:dynamodb:{region}:{account}:table/{}", text(&n)), {
                    let arn = format!("arn:aws:dynamodb:{region}:{account}:table/{}", text(&n));
                    let r = request("dynamodb", "ListTagsOfResource", json!({"ResourceArn": arn}));
                    tags(&self.read(r).await?["Tags"], "Key", "Value")
                });
            }
            "kinesis" => {
                let l = self
                    .read(request("kinesis", "ListStreams", json!({})))
                    .await?;
                each!(l["StreamNames"], n => format!("arn:aws:kinesis:{region}:{account}:stream/{}", text(&n)), {
                    let r = request("kinesis", "ListTagsForStream", json!({"StreamName": n}));
                    tags(&self.read(r).await?["Tags"], "Key", "Value")
                });
            }
            "secretsmanager" => {
                let l = self
                    .read(request("secretsmanager", "ListSecrets", json!({})))
                    .await?;
                each!(l["SecretList"], s => text(&s["ARN"]), tags(&s["Tags"], "Key", "Value"));
            }
            "kms" => {
                let l = self.read(request("kms", "ListKeys", json!({}))).await?;
                each!(l["Keys"], k => format!("arn:aws:kms:{region}:{account}:key/{}", text(&k["KeyId"])), {
                    let r = request("kms", "ListResourceTags", json!({"KeyId": k["KeyId"]}));
                    tags(&self.read(r).await?["Tags"], "TagKey", "TagValue")
                });
            }
            "states" => {
                let l = self
                    .read(request("sfn", "ListStateMachines", json!({})))
                    .await?;
                each!(l["stateMachines"], m => text(&m["stateMachineArn"]), {
                    let r = request("sfn", "ListTagsForResource", json!({"resourceArn": m["stateMachineArn"]}));
                    tags(&self.read(r).await?["tags"], "key", "value")
                });
            }
            "events" => {
                let l = self.read(request("events", "ListRules", json!({}))).await?;
                each!(l["Rules"], x => text(&x["Arn"]), {
                    let r = request("events", "ListTagsForResource", json!({"ResourceARN": x["Arn"]}));
                    tags(&self.read(r).await?["Tags"], "Key", "Value")
                });
            }
            "logs" => {
                let l = self
                    .read(request("logs", "DescribeLogGroups", json!({})))
                    .await?;
                let group = |g: &Value| {
                    let arn = g["logGroupArn"].as_str().or(g["arn"].as_str());
                    arn.unwrap_or_default().trim_end_matches(":*").to_string()
                };
                each!(l["logGroups"], g => group(&g), {
                    let r = request("logs", "ListTagsForResource", json!({"resourceArn": group(&g)}));
                    tags(&self.read(r).await?["tags"], "Key", "Value")
                });
            }
            "pipes" => {
                let l = self
                    .read(request("pipes", "ListPipes", Value::Null))
                    .await?;
                each!(l["Pipes"], p => text(&p["Arn"]), {
                    let r = request("pipes", "ListTagsForResource", Value::Null)
                        .path("resourceArn", &text(&p["Arn"]));
                    tags(&self.read(r).await?["tags"], "Key", "Value")
                });
            }
            "firehose" => {
                let l = self
                    .read(request(
                        "firehose",
                        "ListDeliveryStreams",
                        json!({"Limit": 10000}),
                    ))
                    .await?;
                each!(l["DeliveryStreamNames"], n => format!("arn:aws:firehose:{region}:{account}:deliverystream/{}", text(&n)), {
                    let r = request("firehose", "ListTagsForDeliveryStream", json!({"DeliveryStreamName": n}));
                    tags(&self.read(r).await?["Tags"], "Key", "Value")
                });
            }
            "kafka" => {
                let l = self
                    .read(request("kafka", "ListClustersV2", Value::Null))
                    .await?;
                each!(l["clusterInfoList"], c => text(&c["clusterArn"]), tags(&c["tags"], "Key", "Value"));
            }
            "scheduler" => {
                let l = self
                    .read(request("scheduler", "ListScheduleGroups", Value::Null))
                    .await?;
                each!(l["ScheduleGroups"], g => text(&g["Arn"]), {
                    let r = request("scheduler", "ListTagsForResource", Value::Null)
                        .path("ResourceArn", &text(&g["Arn"]));
                    tags(&self.read(r).await?["Tags"], "Key", "Value")
                });
            }
            _ => {}
        }
        Ok(out)
    }

    async fn bucket_tags(&self, bucket: &str, who: Principal) -> Result<Tags, CloudError> {
        let r = request("s3", "GetBucketTagging", Value::Null).path("Bucket", bucket);
        match self.call(who, r).await {
            Ok(v) => Ok(tags(&v["Tagging"]["TagSet"]["Tag"], "Key", "Value")),
            Err(e) if targets::error_text(&e).0 == "NoSuchTagSet" => Ok(Tags::new()),
            Err(e) => Err(e),
        }
    }

    /// Adds `add` to, or removes `remove` from, the resource `arn`, as the caller.
    pub async fn change(&self, arn: &str, add: &Tags, remove: &[String]) -> Result<(), CloudError> {
        check_names_one_here(arn, &self.ctx.scope)?;
        let adding = !add.is_empty();
        let name = arn.splitn(6, ':').nth(5).unwrap_or_default();
        let last = name.rsplit(['/', ':']).next().unwrap_or_default();
        let map = || json!(add);
        let list = || pairs(add, "Key", "Value");
        let resource_arn = |service, body_add: Value| match adding {
            true => request(
                service,
                "TagResource",
                json!({"ResourceArn": arn, "Tags": body_add}),
            ),
            false => request(
                service,
                "UntagResource",
                json!({"ResourceArn": arn, "TagKeys": remove}),
            ),
        };
        let r = match arn.split(':').nth(2).unwrap_or_default() {
            "s3" => {
                let caller = self.ctx.principal.clone();
                let mut all = self.bucket_tags(name, caller).await?;
                all.extend(add.clone());
                all.retain(|k, _| !remove.contains(k));
                match all.is_empty() {
                    true => request("s3", "DeleteBucketTagging", Value::Null),
                    false => request(
                        "s3",
                        "PutBucketTagging",
                        json!({"Tagging": {"TagSet": {"Tag": pairs(&all, "Key", "Value")}}}),
                    ),
                }
                .path("Bucket", name)
            }
            "sqs" => {
                let account = arn.split(':').nth(4).unwrap_or_default();
                let base = self.host.config().public_base_url;
                let url = format!("{}/{account}/{name}", base.trim_end_matches('/'));
                match adding {
                    true => request("sqs", "TagQueue", json!({"QueueUrl": url, "Tags": map()})),
                    false => request(
                        "sqs",
                        "UntagQueue",
                        json!({"QueueUrl": url, "TagKeys": remove}),
                    ),
                }
            }
            "sns" => resource_arn("sns", list()),
            "dynamodb" => resource_arn("dynamodb", list()),
            "lambda" => match adding {
                true => request("lambda", "TagResource", json!({"Tags": map()})),
                false => request("lambda", "UntagResource", Value::Null).query("tagKeys", remove),
            }
            .path("Resource", arn),
            "kinesis" => match adding {
                true => request(
                    "kinesis",
                    "AddTagsToStream",
                    json!({"StreamName": last, "Tags": map()}),
                ),
                false => request(
                    "kinesis",
                    "RemoveTagsFromStream",
                    json!({"StreamName": last, "TagKeys": remove}),
                ),
            },
            "secretsmanager" => match adding {
                true => request(
                    "secretsmanager",
                    "TagResource",
                    json!({"SecretId": arn, "Tags": list()}),
                ),
                false => request(
                    "secretsmanager",
                    "UntagResource",
                    json!({"SecretId": arn, "TagKeys": remove}),
                ),
            },
            "kms" => match adding {
                true => request(
                    "kms",
                    "TagResource",
                    json!({"KeyId": arn, "Tags": pairs(add, "TagKey", "TagValue")}),
                ),
                false => request(
                    "kms",
                    "UntagResource",
                    json!({"KeyId": arn, "TagKeys": remove}),
                ),
            },
            "states" => match adding {
                true => request(
                    "sfn",
                    "TagResource",
                    json!({"resourceArn": arn, "tags": pairs(add, "key", "value")}),
                ),
                false => request(
                    "sfn",
                    "UntagResource",
                    json!({"resourceArn": arn, "tagKeys": remove}),
                ),
            },
            "events" => match adding {
                true => request(
                    "events",
                    "TagResource",
                    json!({"ResourceARN": arn, "Tags": list()}),
                ),
                false => request(
                    "events",
                    "UntagResource",
                    json!({"ResourceARN": arn, "TagKeys": remove}),
                ),
            },
            "logs" => match adding {
                true => request(
                    "logs",
                    "TagResource",
                    json!({"resourceArn": arn, "tags": map()}),
                ),
                false => request(
                    "logs",
                    "UntagResource",
                    json!({"resourceArn": arn, "tagKeys": remove}),
                ),
            },
            "pipes" => match adding {
                true => request("pipes", "TagResource", json!({"tags": map()})),
                false => request("pipes", "UntagResource", Value::Null).query("tagKeys", remove),
            }
            .path("resourceArn", arn),
            "firehose" => match adding {
                true => request(
                    "firehose",
                    "TagDeliveryStream",
                    json!({"DeliveryStreamName": last, "Tags": list()}),
                ),
                false => request(
                    "firehose",
                    "UntagDeliveryStream",
                    json!({"DeliveryStreamName": last, "TagKeys": remove}),
                ),
            },
            "kafka" => match adding {
                true => request("kafka", "TagResource", json!({"tags": map()})),
                false => request("kafka", "UntagResource", Value::Null).query("tagKeys", remove),
            }
            .path("ResourceArn", arn),
            "scheduler" => match adding {
                true => request("scheduler", "TagResource", json!({"Tags": list()})),
                false => {
                    request("scheduler", "UntagResource", Value::Null).query("TagKeys", remove)
                }
            }
            .path("ResourceArn", arn),
            other => return Err(refused(format!("MCLE cannot tag {other} resources"))),
        };
        self.call(self.ctx.principal.clone(), r).await.map(drop)
    }
}
