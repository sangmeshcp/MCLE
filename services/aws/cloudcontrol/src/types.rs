//! The resource types, and how their live properties are read. A property is reported only
//! when the service says it; what cannot be read or written in CloudFormation's terms is
//! left out.

use crate::call::{items, missing, optional, Api};
use mcle_engine_stack::Physical;
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Type {
    Bucket,
    Queue,
    Topic,
    Table,
    Function,
    Role,
    ManagedPolicy,
    LogGroup,
    Parameter,
    Secret,
    Key,
    Rule,
    Repository,
}

pub(crate) const TYPES: &[(&str, Type)] = &[
    ("AWS::S3::Bucket", Type::Bucket),
    ("AWS::SQS::Queue", Type::Queue),
    ("AWS::SNS::Topic", Type::Topic),
    ("AWS::DynamoDB::Table", Type::Table),
    ("AWS::Lambda::Function", Type::Function),
    ("AWS::IAM::Role", Type::Role),
    ("AWS::IAM::ManagedPolicy", Type::ManagedPolicy),
    ("AWS::Logs::LogGroup", Type::LogGroup),
    ("AWS::SSM::Parameter", Type::Parameter),
    ("AWS::SecretsManager::Secret", Type::Secret),
    ("AWS::KMS::Key", Type::Key),
    ("AWS::Events::Rule", Type::Rule),
    ("AWS::ECR::Repository", Type::Repository),
];

/// A resource as it is now.
pub(crate) struct Found {
    /// What the CloudFormation handler needs to change or delete it.
    pub physical: Physical,
    /// Properties a caller may write.
    pub properties: Map<String, Value>,
    /// Properties only the service sets.
    pub read_only: Map<String, Value>,
}

impl Found {
    fn new(id: &str) -> Found {
        Found {
            physical: Physical {
                id: id.to_string(),
                attributes: json!({}),
                data: Value::Null,
            },
            properties: Map::new(),
            read_only: Map::new(),
        }
    }

    /// Sets a property, unless the service had nothing to say.
    fn set(&mut self, name: &str, value: Value) {
        let empty = match &value {
            Value::Null => true,
            Value::String(s) => s.is_empty(),
            Value::Array(a) => a.is_empty(),
            Value::Object(o) => o.is_empty(),
            _ => false,
        };
        if !empty {
            self.properties.insert(name.into(), value);
        }
    }

    fn fixed(&mut self, name: &str, value: Value) {
        self.physical.attributes[name] = value.clone();
        self.read_only.insert(name.into(), value);
    }

    pub fn model(&self) -> Value {
        let mut all = self.properties.clone();
        all.extend(self.read_only.clone());
        Value::Object(all)
    }
}

fn number(v: &Value) -> Value {
    match v {
        Value::String(s) => s.parse::<i64>().map_or_else(|_| v.clone(), Value::from),
        other => other.clone(),
    }
}

fn boolean(v: &Value) -> bool {
    v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"))
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A JSON document a service gives as text, percent-encoded or not.
fn document(v: &Value) -> Value {
    let Some(s) = v.as_str() else {
        return v.clone();
    };
    if let Ok(d) = serde_json::from_str(s) {
        return d;
    }
    let mut bytes = Vec::new();
    let mut rest = s.bytes();
    while let Some(b) = rest.next() {
        if b != b'%' {
            bytes.push(b);
            continue;
        }
        let hex: String = rest.by_ref().take(2).map(char::from).collect();
        bytes.push(u8::from_str_radix(&hex, 16).unwrap_or(b'%'));
    }
    serde_json::from_slice(&bytes).unwrap_or_else(|_| v.clone())
}

/// A map, which the query protocol writes as a list of entries.
fn map(v: &Value) -> Value {
    match v.get("entry") {
        Some(entries) => items(entries)
            .iter()
            .map(|e| (text(&e["key"]).to_string(), e["value"].clone()))
            .collect::<Map<_, _>>()
            .into(),
        None => v.clone(),
    }
}

/// `[{Key, Value}]` from a list of pairs under any two names, without AWS's own tags.
fn tag_list(v: &Value, key: &str, value: &str) -> Value {
    items(v)
        .iter()
        .filter(|t| !text(&t[key]).starts_with("aws:"))
        .map(|t| json!({"Key": t[key], "Value": text(&t[value])}))
        .collect()
}

fn map_tags(v: &Value) -> Value {
    v.as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !k.starts_with("aws:"))
        .map(|(k, v)| json!({"Key": k, "Value": v}))
        .collect()
}

pub(crate) async fn read(api: &Api, ty: Type, id: &str) -> Result<Found, CloudError> {
    match ty {
        Type::Bucket => crate::bucket::read(api, id).await,
        Type::Queue => queue(api, id).await,
        Type::Topic => topic(api, id).await,
        Type::Table => table(api, id).await,
        Type::Function => function(api, id).await,
        Type::Role => role(api, id).await,
        Type::ManagedPolicy => managed_policy(api, id).await,
        Type::LogGroup => log_group(api, id).await,
        Type::Parameter => parameter(api, id).await,
        Type::Secret => secret(api, id).await,
        Type::Key => key(api, id).await,
        Type::Rule => rule(api, id).await,
        Type::Repository => repository(api, id).await,
    }
}

/// The primary identifier of a resource a handler has just made.
pub(crate) async fn identifier(api: &Api, ty: Type, physical: &Physical) -> String {
    if ty == Type::Rule {
        if let Some(arn) = physical.attributes["Arn"].as_str() {
            return arn.to_string();
        }
        let body = json!({"Name": physical.id});
        if let Ok(out) = api.call("events", "DescribeRule", body).await {
            return text(&out["Arn"]).to_string();
        }
    }
    physical.id.clone()
}

/// The primary identifiers of every resource of a type, some of which `read` may not find.
pub(crate) async fn list(api: &Api, ty: Type) -> Result<Vec<String>, CloudError> {
    let next = ("NextToken", "NextToken");
    let marker = ("Marker", "Marker");
    let (found, member) = match ty {
        Type::Bucket => {
            let listed = api.call("s3", "ListBuckets", json!({})).await?;
            let result = listed.get("ListAllMyBucketsResult").unwrap_or(&listed);
            let buckets = &result["Buckets"];
            (items(buckets.get("Bucket").unwrap_or(buckets)), "Name")
        }
        Type::Queue => (
            api.pages("sqs", "ListQueues", json!({}), "QueueUrls", next)
                .await?,
            "",
        ),
        Type::Topic => (
            api.pages("sns", "ListTopics", json!({}), "Topics", next)
                .await?,
            "TopicArn",
        ),
        Type::Table => (
            api.pages(
                "dynamodb",
                "ListTables",
                json!({}),
                "TableNames",
                ("ExclusiveStartTableName", "LastEvaluatedTableName"),
            )
            .await?,
            "",
        ),
        Type::Function => {
            let mut all = Vec::new();
            let mut from = String::new();
            loop {
                let query: Vec<(&str, &str)> = match from.as_str() {
                    "" => Vec::new(),
                    m => vec![("Marker", m)],
                };
                let page = api.rest("lambda", "ListFunctions", &[], &query).await?;
                all.extend(items(&page["Functions"]));
                match page["NextMarker"].as_str() {
                    Some(m) if !m.is_empty() && m != from => from = m.to_string(),
                    _ => break,
                }
            }
            (all, "FunctionName")
        }
        Type::Role => (
            api.pages("iam", "ListRoles", json!({}), "Roles", marker)
                .await?,
            "RoleName",
        ),
        Type::ManagedPolicy => (
            api.pages(
                "iam",
                "ListPolicies",
                json!({"Scope": "Local"}),
                "Policies",
                marker,
            )
            .await?,
            "Arn",
        ),
        Type::LogGroup => (
            api.pages(
                "logs",
                "DescribeLogGroups",
                json!({}),
                "logGroups",
                ("nextToken", "nextToken"),
            )
            .await?,
            "logGroupName",
        ),
        Type::Parameter => (
            api.pages("ssm", "DescribeParameters", json!({}), "Parameters", next)
                .await?
                .into_iter()
                .filter(|p| p["Type"] != "SecureString")
                .collect(),
            "Name",
        ),
        Type::Secret => (
            api.pages(
                "secretsmanager",
                "ListSecrets",
                json!({}),
                "SecretList",
                next,
            )
            .await?,
            "ARN",
        ),
        Type::Key => (
            api.pages(
                "kms",
                "ListKeys",
                json!({}),
                "Keys",
                ("Marker", "NextMarker"),
            )
            .await?,
            "KeyId",
        ),
        Type::Rule => (
            api.pages("events", "ListRules", json!({}), "Rules", next)
                .await?,
            "Arn",
        ),
        Type::Repository => (
            api.pages(
                "ecr",
                "DescribeRepositories",
                json!({}),
                "repositories",
                ("nextToken", "nextToken"),
            )
            .await?,
            "repositoryName",
        ),
    };
    Ok(found
        .iter()
        .map(|v| match member {
            "" => v,
            m => &v[m],
        })
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect())
}

const QUEUE_NUMBERS: &[&str] = &[
    "DelaySeconds",
    "MaximumMessageSize",
    "MessageRetentionPeriod",
    "ReceiveMessageWaitTimeSeconds",
    "VisibilityTimeout",
    "KmsDataKeyReusePeriodSeconds",
];

async fn queue(api: &Api, url: &str) -> Result<Found, CloudError> {
    let out = api
        .call(
            "sqs",
            "GetQueueAttributes",
            json!({"QueueUrl": url, "AttributeNames": ["All"]}),
        )
        .await
        .map_err(|e| match e.code.contains("NonExistentQueue") {
            true => missing(url),
            false => e,
        })?;
    let a = &out["Attributes"];
    let mut f = Found::new(url);
    let name = url.rsplit('/').next().unwrap_or_default();
    f.set("QueueName", json!(name));
    for k in QUEUE_NUMBERS {
        f.set(k, number(&a[*k]));
    }
    for k in ["RedrivePolicy", "RedriveAllowPolicy"] {
        f.set(k, document(&a[k]));
    }
    for k in [
        "DeduplicationScope",
        "FifoThroughputLimit",
        "KmsMasterKeyId",
    ] {
        f.set(k, a[k].clone());
    }
    for k in [
        "FifoQueue",
        "ContentBasedDeduplication",
        "SqsManagedSseEnabled",
    ] {
        if !a[k].is_null() {
            f.set(k, json!(boolean(&a[k])));
        }
    }
    let tags = api
        .call("sqs", "ListQueueTags", json!({"QueueUrl": url}))
        .await?;
    f.set("Tags", map_tags(&tags["Tags"]));
    f.fixed("Arn", a["QueueArn"].clone());
    f.fixed("QueueUrl", json!(url));
    Ok(f)
}

async fn topic(api: &Api, arn: &str) -> Result<Found, CloudError> {
    let out = api
        .call("sns", "GetTopicAttributes", json!({"TopicArn": arn}))
        .await?;
    let a = map(&out["Attributes"]);
    let mut f = Found::new(arn);
    f.set("TopicName", json!(arn.rsplit(':').next()));
    for k in [
        "DisplayName",
        "KmsMasterKeyId",
        "SignatureVersion",
        "TracingConfig",
    ] {
        f.set(k, a[k].clone());
    }
    for k in ["FifoTopic", "ContentBasedDeduplication"] {
        if boolean(&a[k]) {
            f.set(k, json!(true));
        }
    }
    let subscribed = api
        .pages(
            "sns",
            "ListSubscriptionsByTopic",
            json!({"TopicArn": arn}),
            "Subscriptions",
            ("NextToken", "NextToken"),
        )
        .await?;
    f.set(
        "Subscription",
        subscribed
            .iter()
            .map(|s| json!({"Protocol": s["Protocol"], "Endpoint": s["Endpoint"]}))
            .collect(),
    );
    let tags = api
        .call("sns", "ListTagsForResource", json!({"ResourceArn": arn}))
        .await?;
    f.set("Tags", tag_list(&tags["Tags"], "Key", "Value"));
    f.fixed("TopicArn", json!(arn));
    Ok(f)
}

async fn table(api: &Api, name: &str) -> Result<Found, CloudError> {
    let named = json!({"TableName": name});
    let t = api.call("dynamodb", "DescribeTable", named.clone()).await?["Table"].clone();
    let mut f = Found::new(name);
    f.set("TableName", json!(name));
    f.set("KeySchema", t["KeySchema"].clone());
    f.set("AttributeDefinitions", t["AttributeDefinitions"].clone());
    let on_demand = t["BillingModeSummary"]["BillingMode"] == "PAY_PER_REQUEST";
    let throughput = |v: &Value| match on_demand {
        true => Value::Null,
        false => json!({
            "ReadCapacityUnits": v["ReadCapacityUnits"],
            "WriteCapacityUnits": v["WriteCapacityUnits"],
        }),
    };
    f.set(
        "BillingMode",
        json!(if on_demand {
            "PAY_PER_REQUEST"
        } else {
            "PROVISIONED"
        }),
    );
    f.set(
        "ProvisionedThroughput",
        throughput(&t["ProvisionedThroughput"]),
    );
    for (member, global) in [
        ("GlobalSecondaryIndexes", true),
        ("LocalSecondaryIndexes", false),
    ] {
        let indexes = items(&t[member])
            .iter()
            .map(|i| {
                let mut out = json!({
                    "IndexName": i["IndexName"],
                    "KeySchema": i["KeySchema"],
                    "Projection": i["Projection"],
                });
                let units = throughput(&i["ProvisionedThroughput"]);
                if global && !units.is_null() {
                    out["ProvisionedThroughput"] = units;
                }
                out
            })
            .collect();
        f.set(member, indexes);
    }
    if boolean(&t["StreamSpecification"]["StreamEnabled"]) {
        f.set(
            "StreamSpecification",
            json!({"StreamViewType": t["StreamSpecification"]["StreamViewType"]}),
        );
        f.fixed("StreamArn", t["LatestStreamArn"].clone());
    }
    if !t["DeletionProtectionEnabled"].is_null() {
        f.set(
            "DeletionProtectionEnabled",
            t["DeletionProtectionEnabled"].clone(),
        );
    }
    f.set("TableClass", t["TableClassSummary"]["TableClass"].clone());
    let ttl = api
        .call("dynamodb", "DescribeTimeToLive", named.clone())
        .await?["TimeToLiveDescription"]
        .clone();
    if ttl["TimeToLiveStatus"] == "ENABLED" {
        f.set(
            "TimeToLiveSpecification",
            json!({"AttributeName": ttl["AttributeName"], "Enabled": true}),
        );
    }
    let backups = api
        .call("dynamodb", "DescribeContinuousBackups", named)
        .await?;
    let recovery = &backups["ContinuousBackupsDescription"]["PointInTimeRecoveryDescription"];
    if recovery["PointInTimeRecoveryStatus"] == "ENABLED" {
        f.set(
            "PointInTimeRecoverySpecification",
            json!({"PointInTimeRecoveryEnabled": true}),
        );
    }
    let tags = api
        .call(
            "dynamodb",
            "ListTagsOfResource",
            json!({"ResourceArn": t["TableArn"]}),
        )
        .await?;
    f.set("Tags", tag_list(&tags["Tags"], "Key", "Value"));
    f.fixed("Arn", t["TableArn"].clone());
    Ok(f)
}

async fn function(api: &Api, name: &str) -> Result<Found, CloudError> {
    let path = [("FunctionName", name)];
    let out = api.rest("lambda", "GetFunction", &path, &[]).await?;
    let c = &out["Configuration"];
    let mut f = Found::new(name);
    for k in [
        "FunctionName",
        "PackageType",
        "Role",
        "Runtime",
        "Handler",
        "Description",
        "Architectures",
    ] {
        f.set(k, c[k].clone());
    }
    for k in ["Timeout", "MemorySize"] {
        f.set(k, number(&c[k]));
    }
    f.set(
        "Layers",
        items(&c["Layers"])
            .iter()
            .map(|l| l["Arn"].clone())
            .collect(),
    );
    if c["Environment"]["Variables"]
        .as_object()
        .is_some_and(|o| !o.is_empty())
    {
        f.set(
            "Environment",
            json!({"Variables": c["Environment"]["Variables"]}),
        );
    }
    if !text(&c["DeadLetterConfig"]["TargetArn"]).is_empty() {
        f.set(
            "DeadLetterConfig",
            json!({"TargetArn": c["DeadLetterConfig"]["TargetArn"]}),
        );
    }
    f.set("TracingConfig", c["TracingConfig"].clone());
    f.set("EphemeralStorage", c["EphemeralStorage"].clone());
    f.set(
        "ReservedConcurrentExecutions",
        out["Concurrency"]["ReservedConcurrentExecutions"].clone(),
    );
    f.set("Tags", map_tags(&out["Tags"]));
    f.fixed("Arn", c["FunctionArn"].clone());
    Ok(f)
}

async fn role(api: &Api, name: &str) -> Result<Found, CloudError> {
    let named = json!({"RoleName": name});
    let r = api.call("iam", "GetRole", named.clone()).await?["Role"].clone();
    let mut f = Found::new(name);
    for k in ["RoleName", "Path", "Description"] {
        f.set(k, r[k].clone());
    }
    f.set(
        "AssumeRolePolicyDocument",
        document(&r["AssumeRolePolicyDocument"]),
    );
    f.set("MaxSessionDuration", number(&r["MaxSessionDuration"]));
    f.set(
        "PermissionsBoundary",
        r["PermissionsBoundary"]["PermissionsBoundaryArn"].clone(),
    );
    let marker = ("Marker", "Marker");
    let attached = api
        .pages(
            "iam",
            "ListAttachedRolePolicies",
            named.clone(),
            "AttachedPolicies",
            marker,
        )
        .await?;
    f.set(
        "ManagedPolicyArns",
        attached.iter().map(|p| p["PolicyArn"].clone()).collect(),
    );
    let mut inline = Vec::new();
    for policy in api
        .pages("iam", "ListRolePolicies", named, "PolicyNames", marker)
        .await?
    {
        let got = api
            .call(
                "iam",
                "GetRolePolicy",
                json!({"RoleName": name, "PolicyName": policy}),
            )
            .await?;
        inline.push(json!({
            "PolicyName": policy,
            "PolicyDocument": document(&got["PolicyDocument"]),
        }));
    }
    f.set("Policies", Value::Array(inline));
    f.set("Tags", tag_list(&r["Tags"], "Key", "Value"));
    f.fixed("Arn", r["Arn"].clone());
    f.fixed("RoleId", r["RoleId"].clone());
    Ok(f)
}

async fn managed_policy(api: &Api, arn: &str) -> Result<Found, CloudError> {
    let p = api
        .call("iam", "GetPolicy", json!({"PolicyArn": arn}))
        .await?["Policy"]
        .clone();
    let version = api
        .call(
            "iam",
            "GetPolicyVersion",
            json!({"PolicyArn": arn, "VersionId": p["DefaultVersionId"]}),
        )
        .await?;
    let mut f = Found::new(arn);
    f.set("ManagedPolicyName", p["PolicyName"].clone());
    f.set("Path", p["Path"].clone());
    f.set("Description", p["Description"].clone());
    f.set(
        "PolicyDocument",
        document(&version["PolicyVersion"]["Document"]),
    );
    let entities = api
        .call("iam", "ListEntitiesForPolicy", json!({"PolicyArn": arn}))
        .await?;
    for (member, from, name) in [
        ("Roles", "PolicyRoles", "RoleName"),
        ("Users", "PolicyUsers", "UserName"),
    ] {
        f.set(
            member,
            items(&entities[from])
                .iter()
                .map(|e| e[name].clone())
                .collect(),
        );
    }
    f.fixed("PolicyArn", json!(arn));
    Ok(f)
}

async fn log_group(api: &Api, name: &str) -> Result<Found, CloudError> {
    let listed = api
        .pages(
            "logs",
            "DescribeLogGroups",
            json!({"logGroupNamePrefix": name}),
            "logGroups",
            ("nextToken", "nextToken"),
        )
        .await?;
    let g = listed
        .iter()
        .find(|g| g["logGroupName"] == name)
        .ok_or_else(|| missing(name))?;
    let mut f = Found::new(name);
    f.set("LogGroupName", json!(name));
    f.set("RetentionInDays", number(&g["retentionInDays"]));
    let tags = api
        .call("logs", "ListTagsLogGroup", json!({"logGroupName": name}))
        .await?;
    f.set("Tags", map_tags(&tags["tags"]));
    f.fixed("Arn", g["arn"].clone());
    Ok(f)
}

async fn parameter(api: &Api, name: &str) -> Result<Found, CloudError> {
    let p = api
        .call("ssm", "GetParameter", json!({"Name": name}))
        .await?["Parameter"]
        .clone();
    if p["Type"] == "SecureString" {
        return Err(
            CloudError::invalid("Cloud Control does not handle SecureString parameters")
                .with_code("UnsupportedActionException"),
        );
    }
    let mut f = Found::new(name);
    f.set("Name", json!(name));
    f.set("Type", p["Type"].clone());
    f.properties.insert("Value".into(), p["Value"].clone());
    let described = api
        .call(
            "ssm",
            "DescribeParameters",
            json!({"ParameterFilters": [{"Key": "Name", "Values": [name]}]}),
        )
        .await?;
    if let Some(d) = items(&described["Parameters"]).first() {
        for k in ["Description", "AllowedPattern", "Tier"] {
            f.set(k, d[k].clone());
        }
    }
    let tags = api
        .call(
            "ssm",
            "ListTagsForResource",
            json!({"ResourceType": "Parameter", "ResourceId": name}),
        )
        .await?;
    let tags: Map<String, Value> = items(&tags["TagList"])
        .iter()
        .filter(|t| !text(&t["Key"]).starts_with("aws:"))
        .map(|t| (text(&t["Key"]).to_string(), t["Value"].clone()))
        .collect();
    f.set("Tags", Value::Object(tags));
    Ok(f)
}

async fn secret(api: &Api, id: &str) -> Result<Found, CloudError> {
    let s = api
        .call("secretsmanager", "DescribeSecret", json!({"SecretId": id}))
        .await?;
    if !s["DeletedDate"].is_null() {
        return Err(missing(id));
    }
    let arn = s["ARN"].clone();
    let mut f = Found::new(text(&arn));
    for k in ["Name", "Description", "KmsKeyId"] {
        f.set(k, s[k].clone());
    }
    f.set("Tags", tag_list(&s["Tags"], "Key", "Value"));
    f.fixed("Id", arn);
    Ok(f)
}

async fn key(api: &Api, id: &str) -> Result<Found, CloudError> {
    let named = json!({"KeyId": id});
    let k = api.call("kms", "DescribeKey", named.clone()).await?["KeyMetadata"].clone();
    if k["KeyState"] == "PendingDeletion" || k["KeyManager"] == "AWS" {
        return Err(missing(id));
    }
    let mut f = Found::new(text(&k["KeyId"]));
    f.set("Description", k["Description"].clone());
    f.set("KeyUsage", k["KeyUsage"].clone());
    f.set("KeySpec", k["KeySpec"].clone());
    for (name, from) in [("MultiRegion", "MultiRegion"), ("Enabled", "Enabled")] {
        f.set(name, json!(boolean(&k[from])));
    }
    let policy = api
        .call(
            "kms",
            "GetKeyPolicy",
            json!({"KeyId": id, "PolicyName": "default"}),
        )
        .await?;
    f.set("KeyPolicy", document(&policy["Policy"]));
    // Only symmetric keys rotate.
    if k["KeySpec"] == "SYMMETRIC_DEFAULT" {
        let rotation = api
            .call("kms", "GetKeyRotationStatus", named.clone())
            .await?;
        f.set(
            "EnableKeyRotation",
            json!(boolean(&rotation["KeyRotationEnabled"])),
        );
    }
    let tags = api.call("kms", "ListResourceTags", named).await?;
    f.set("Tags", tag_list(&tags["Tags"], "TagKey", "TagValue"));
    f.fixed("Arn", k["Arn"].clone());
    f.fixed("KeyId", k["KeyId"].clone());
    Ok(f)
}

async fn rule(api: &Api, arn: &str) -> Result<Found, CloudError> {
    // Rules of the default bus only, as the handler writes them.
    let name = arn
        .split_once(":rule/")
        .map(|(_, n)| n)
        .filter(|n| !n.contains('/'))
        .ok_or_else(|| missing(arn))?;
    let r = api
        .call("events", "DescribeRule", json!({"Name": name}))
        .await?;
    if r["Arn"] != arn {
        return Err(missing(arn));
    }
    let mut f = Found::new(name);
    for k in [
        "Name",
        "Description",
        "ScheduleExpression",
        "State",
        "RoleArn",
    ] {
        f.set(k, r[k].clone());
    }
    f.set("EventPattern", document(&r["EventPattern"]));
    let targets = api
        .pages(
            "events",
            "ListTargetsByRule",
            json!({"Rule": name}),
            "Targets",
            ("NextToken", "NextToken"),
        )
        .await?;
    f.set("Targets", Value::Array(targets));
    f.fixed("Arn", json!(arn));
    Ok(f)
}

async fn repository(api: &Api, name: &str) -> Result<Found, CloudError> {
    let listed = api
        .pages(
            "ecr",
            "DescribeRepositories",
            json!({}),
            "repositories",
            ("nextToken", "nextToken"),
        )
        .await?;
    let r = listed
        .iter()
        .find(|r| r["repositoryName"] == name)
        .ok_or_else(|| missing(name))?;
    let named = json!({"repositoryName": name});
    let mut f = Found::new(name);
    f.set("RepositoryName", json!(name));
    f.set("ImageTagMutability", r["imageTagMutability"].clone());
    if !r["imageScanningConfiguration"].is_null() {
        f.set(
            "ImageScanningConfiguration",
            json!({"ScanOnPush": boolean(&r["imageScanningConfiguration"]["scanOnPush"])}),
        );
    }
    let encryption = &r["encryptionConfiguration"];
    if !encryption.is_null() {
        let mut out = json!({"EncryptionType": encryption["encryptionType"]});
        if !encryption["kmsKey"].is_null() {
            out["KmsKey"] = encryption["kmsKey"].clone();
        }
        f.set("EncryptionConfiguration", out);
    }
    if let Some(p) = optional(api.call("ecr", "GetLifecyclePolicy", named.clone()).await)? {
        f.set(
            "LifecyclePolicy",
            json!({"LifecyclePolicyText": p["lifecyclePolicyText"]}),
        );
    }
    if let Some(p) = optional(api.call("ecr", "GetRepositoryPolicy", named).await)? {
        f.set("RepositoryPolicyText", document(&p["policyText"]));
    }
    let tags = api
        .call(
            "ecr",
            "ListTagsForResource",
            json!({"resourceArn": r["repositoryArn"]}),
        )
        .await?;
    f.set("Tags", tag_list(&tags["tags"], "Key", "Value"));
    f.fixed("Arn", r["repositoryArn"].clone());
    f.fixed("RepositoryUri", r["repositoryUri"].clone());
    Ok(f)
}
