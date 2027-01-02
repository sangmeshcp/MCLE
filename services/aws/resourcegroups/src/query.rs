//! Tag queries, and the members they select.

use crate::{arn, bad, location, ResourceGroups};
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::{CloudError, RequestContext, ResourceId};
use serde_json::{json, Value};

const ALL: &str = "AWS::AllSupported";

/// Resource types the Tagging API lists: the service of the ARN, the prefix of its resource
/// part and the CloudFormation type.
const TYPES: [(&str, &str, &str); 15] = [
    ("dynamodb", "table/", "AWS::DynamoDB::Table"),
    ("events", "rule/", "AWS::Events::Rule"),
    ("firehose", "", "AWS::KinesisFirehose::DeliveryStream"),
    ("kafka", "", "AWS::MSK::Cluster"),
    ("kinesis", "", "AWS::Kinesis::Stream"),
    ("kms", "key/", "AWS::KMS::Key"),
    ("lambda", "function:", "AWS::Lambda::Function"),
    ("logs", "log-group:", "AWS::Logs::LogGroup"),
    ("pipes", "", "AWS::Pipes::Pipe"),
    ("s3", "", "AWS::S3::Bucket"),
    ("scheduler", "", "AWS::Scheduler::ScheduleGroup"),
    ("secretsmanager", "", "AWS::SecretsManager::Secret"),
    ("sns", "", "AWS::SNS::Topic"),
    ("sqs", "", "AWS::SQS::Queue"),
    ("states", "", "AWS::StepFunctions::StateMachine"),
];

fn type_of(arn: &str) -> Option<&'static str> {
    let mut parts = arn.splitn(6, ':');
    let service = parts.nth(2)?;
    let resource = parts.nth(2)?;
    TYPES
        .iter()
        .find(|(s, prefix, _)| *s == service && resource.starts_with(prefix))
        .map(|t| t.2)
}

pub(crate) struct Query {
    types: Vec<String>,
    tags: Value,
}

impl Query {
    pub(crate) fn parse(v: &Value) -> Result<Query, CloudError> {
        match v["Type"].as_str() {
            Some("TAG_FILTERS_1_0") => {}
            Some("CLOUDFORMATION_STACK_1_0") => {
                return Err(bad("MCLE does not support CloudFormation stack queries"))
            }
            _ => return Err(bad("ResourceQuery needs a Type")),
        }
        let text = v["Query"].as_str().unwrap_or_default();
        let q: Value = serde_json::from_str(text)
            .ok()
            .filter(|q: &Value| q.is_object() && text.len() <= 4096)
            .ok_or_else(|| bad("Query is a JSON object of at most 4096 characters"))?;
        let types: Vec<String> = q["ResourceTypeFilters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        if types.is_empty() || types.iter().any(|t| !t.starts_with("AWS::")) {
            return Err(bad("ResourceTypeFilters lists AWS::Service::Type names"));
        }
        let tags = match &q["TagFilters"] {
            Value::Null => json!([]),
            t => t.clone(),
        };
        let ok = tags
            .as_array()
            .is_some_and(|a| a.len() <= 50 && a.iter().all(|f| f["Key"].as_str().is_some()));
        match ok {
            true => Ok(Query { types, tags }),
            false => Err(bad("TagFilters is a list of Key and Values")),
        }
    }

    fn wants(&self, kind: &str) -> bool {
        self.types.iter().any(|t| t == ALL || t == kind)
    }

    fn unsupported(&self) -> Vec<Value> {
        self.types
            .iter()
            .filter(|t| *t != ALL && !TYPES.iter().any(|k| k.2 == *t))
            .map(|t| {
                json!({
                    "ErrorCode": "RESOURCE_TYPE_NOT_SUPPORTED",
                    "Message": format!("MCLE does not list {t} resources"),
                })
            })
            .collect()
    }
}

/// A page of `items` sorted by key, after `after`.
pub(crate) fn page<T>(
    mut items: Vec<(String, T)>,
    size: Option<u64>,
    after: Option<&str>,
) -> Result<(Vec<T>, Option<String>), CloudError> {
    let size = size
        .filter(|n| (1..=50).contains(n))
        .ok_or_else(|| bad("MaxResults must be between 1 and 50"))?;
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let after = after.unwrap_or_default();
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

impl ResourceGroups {
    /// ARNs and types of the resources a query selects.
    async fn select(
        &self,
        ctx: &RequestContext,
        q: &Query,
    ) -> Result<Vec<(String, &'static str)>, CloudError> {
        let (account, region) = location(ctx);
        let mut out = Vec::new();
        let mut token = String::new();
        loop {
            let who = As {
                sandbox: &ctx.sandbox,
                principal: ctx.principal.clone(),
                origin: ResourceId::Arn {
                    partition: "aws".into(),
                    service: "resource-groups".into(),
                    region: region.clone(),
                    account: account.clone(),
                    resource: "*".into(),
                },
                depth: 1,
            };
            let call = Call::new(
                "tagging",
                "GetResources",
                json!({
                    "TagFilters": q.tags, "ResourcesPerPage": 100, "PaginationToken": token,
                }),
            );
            let answer = targets::invoke(&self.host, who, &arn(ctx, "*"), call).await?;
            let body = targets::response_json(&answer);
            for r in body["ResourceTagMappingList"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let resource = r["ResourceARN"].as_str().unwrap_or_default();
                if let Some(kind) = type_of(resource).filter(|k| q.wants(k)) {
                    out.push((resource.to_string(), kind));
                }
            }
            token = body["PaginationToken"].as_str().unwrap_or_default().into();
            if token.is_empty() {
                return Ok(out);
            }
        }
    }

    pub(crate) async fn search(
        &self,
        ctx: &RequestContext,
        resource_query: &Value,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let q = Query::parse(resource_query)?;
        let items = self
            .select(ctx, &q)
            .await?
            .into_iter()
            .map(|(arn, kind)| {
                let item = json!({ "ResourceArn": arn, "ResourceType": kind });
                (arn, item)
            })
            .collect();
        let size = b["MaxResults"].as_u64().or(Some(50));
        let (found, next) = page(items, size, b["NextToken"].as_str())?;
        let mut out = json!({ "ResourceIdentifiers": found, "QueryErrors": q.unsupported() });
        if let Some(next) = next {
            out["NextToken"] = json!(next);
        }
        Ok(out)
    }

    pub(crate) async fn members(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let group = self.group(ctx, Self::named(b))?;
        // Only a query gives a group members here: GroupResources is not implemented.
        if group.query.is_null() {
            return Ok(json!({ "ResourceIdentifiers": [], "Resources": [] }));
        }
        let mut q = Query::parse(&group.query)?;
        for f in b["Filters"].as_array().into_iter().flatten() {
            if f["Name"] != "resource-type" {
                return Err(bad("the only filter is resource-type"));
            }
            let values: Vec<&str> = f["Values"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let narrowed = TYPES
                .iter()
                .map(|t| t.2)
                .filter(|k| q.wants(k) && values.contains(k));
            q.types = narrowed.map(String::from).collect();
        }
        let mut items = Vec::new();
        for (arn, kind) in self.select(ctx, &q).await? {
            let id = json!({ "ResourceArn": arn, "ResourceType": kind });
            items.push((arn, id));
        }
        let size = b["MaxResults"].as_u64().or(Some(50));
        let (found, next) = page(items, size, b["NextToken"].as_str())?;
        let resources: Vec<Value> = found.iter().map(|i| json!({ "Identifier": i })).collect();
        let mut out = json!({
            "ResourceIdentifiers": found, "Resources": resources,
            "QueryErrors": q.unsupported(),
        });
        if let Some(next) = next {
            out["NextToken"] = json!(next);
        }
        Ok(out)
    }
}
