//! EventBridge rules (on the default bus) and ECR repositories.

use super::*;

const TRANSFORMER: &[Prop] = &[
    p("InputPathsMap", Kind::Json),
    p("InputTemplate", Kind::Str).req(),
];
const SQS_PARAMETERS: &[Prop] = &[p("MessageGroupId", Kind::Str).req()];
const DEAD_LETTER: &[Prop] = &[p("Arn", Kind::Str)];
const RETRY: &[Prop] = &[
    p("MaximumRetryAttempts", Kind::Num),
    p("MaximumEventAgeInSeconds", Kind::Num),
];
const TARGET: &[Prop] = &[
    p("Id", Kind::Str).req(),
    p("Arn", Kind::Str).req(),
    p("Input", Kind::Str),
    p("InputPath", Kind::Str),
    p("RoleArn", Kind::Str),
    p("InputTransformer", Kind::Struct(TRANSFORMER)),
    p("SqsParameters", Kind::Struct(SQS_PARAMETERS)),
    p("DeadLetterConfig", Kind::Struct(DEAD_LETTER)),
    p("RetryPolicy", Kind::Struct(RETRY)),
];

pub static RULE: TypeDef = TypeDef {
    name: "AWS::Events::Rule",
    props: &[
        p("Name", Kind::Str).fixed(),
        p("EventBusName", Kind::Enum(&["default"])).fixed(),
        p("Description", Kind::Str),
        p("ScheduleExpression", Kind::Str),
        p("EventPattern", Kind::Json),
        p("State", Kind::Enum(&["ENABLED", "DISABLED"])),
        p("RoleArn", Kind::Str),
        p("Targets", Kind::List(&Kind::Struct(TARGET))),
    ],
    attributes: &["Arn"],
    handler: &Rule,
};

struct Rule;

fn events(e: CloudError) -> StackError {
    failed("EventBridge", e)
}

fn target(t: &Value) -> Value {
    let mut out = t.clone();
    if let Some(r) = t.get("RetryPolicy").and_then(Value::as_object) {
        out["RetryPolicy"] = Value::Object(r.iter().map(|(k, v)| (k.clone(), number(v))).collect());
    }
    out
}

/// Writes the rule and makes its targets the ones listed.
async fn put_rule(
    api: &Api<'_>,
    name: &str,
    old: &Value,
    new: &Value,
) -> Result<Value, StackError> {
    let mut body = json!({ "Name": name });
    for k in [
        "Description",
        "ScheduleExpression",
        "State",
        "RoleArn",
        "EventBusName",
    ] {
        if !new[k].is_null() {
            body[k] = new[k].clone();
        }
    }
    if !new["EventPattern"].is_null() {
        body["EventPattern"] = json!(match &new["EventPattern"] {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        });
    }
    let out = api.call("events", "PutRule", body).await.map_err(events)?;
    let made = Physical {
        id: name.to_string(),
        attributes: json!({"Arn": out["RuleArn"]}),
        data: Value::Null,
    };
    let dropped: Vec<&Value> = list(&old["Targets"])
        .filter(|t| list(&new["Targets"]).all(|x| x["Id"] != t["Id"]))
        .map(|t| &t["Id"])
        .collect();
    if !dropped.is_empty() {
        api.call(
            "events",
            "RemoveTargets",
            json!({"Rule": name, "Ids": dropped}),
        )
        .await
        .map_err(|e| events(e).with_physical(made.clone()))?;
    }
    let targets: Vec<Value> = list(&new["Targets"]).map(target).collect();
    if !targets.is_empty() {
        let put = api
            .call(
                "events",
                "PutTargets",
                json!({"Rule": name, "Targets": targets}),
            )
            .await
            .map_err(|e| events(e).with_physical(made.clone()))?;
        if put["FailedEntryCount"].as_u64().unwrap_or(0) > 0 {
            let why = text(&put["FailedEntries"][0]["ErrorMessage"]);
            return Err(StackError::new(format!("PutTargets failed: {why}")).with_physical(made));
        }
    }
    Ok(out["RuleArn"].clone())
}

#[async_trait::async_trait]
impl Handler for Rule {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["Name"] {
            Value::Null => api.name(64),
            v => text(v),
        };
        let found = exists(
            "EventBridge",
            api.call("events", "DescribeRule", json!({ "Name": name }))
                .await,
        )?;
        claim(api, found.is_some(), "AWS::Events::Rule", &name)?;
        let arn = put_rule(api, &name, &Value::Null, props).await?;
        Ok(Physical {
            id: name,
            attributes: json!({ "Arn": arn }),
            data: Value::Null,
        })
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        put_rule(api, &current.id, old, new).await?;
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        let ids: Vec<&Value> = list(&props["Targets"]).map(|t| &t["Id"]).collect();
        if !ids.is_empty() {
            gone(
                "EventBridge",
                api.call(
                    "events",
                    "RemoveTargets",
                    json!({"Rule": current.id, "Ids": ids}),
                )
                .await,
            )?;
        }
        gone(
            "EventBridge",
            api.call("events", "DeleteRule", json!({"Name": current.id}))
                .await,
        )
    }
}

const SCANNING: &[Prop] = &[p("ScanOnPush", Kind::Bool)];
const ENCRYPTION: &[Prop] = &[
    p("EncryptionType", Kind::Enum(&["AES256", "KMS"])).req(),
    p("KmsKey", Kind::Str),
];
const LIFECYCLE: &[Prop] = &[p("LifecyclePolicyText", Kind::Str)];

pub static REPOSITORY: TypeDef = TypeDef {
    name: "AWS::ECR::Repository",
    props: &[
        p("RepositoryName", Kind::Str).fixed(),
        p("ImageTagMutability", Kind::Enum(&["MUTABLE", "IMMUTABLE"])).fixed(),
        p("ImageScanningConfiguration", Kind::Struct(SCANNING)).fixed(),
        p("EncryptionConfiguration", Kind::Struct(ENCRYPTION)).fixed(),
        p("LifecyclePolicy", Kind::Struct(LIFECYCLE)),
        p("RepositoryPolicyText", Kind::Json),
        p("EmptyOnDelete", Kind::Bool),
        p("Tags", TAGS),
    ],
    attributes: &["Arn", "RepositoryUri"],
    handler: &Repository,
};

struct Repository;

fn ecr(e: CloudError) -> StackError {
    failed("Ecr", e)
}

async fn policies(api: &Api<'_>, name: &str, old: &Value, new: &Value) -> Result<(), StackError> {
    let lifecycle = |v: &Value| v["LifecyclePolicy"]["LifecyclePolicyText"].clone();
    if lifecycle(old) != lifecycle(new) {
        let text = lifecycle(new);
        if text.is_null() {
            gone(
                "Ecr",
                api.call(
                    "ecr",
                    "DeleteLifecyclePolicy",
                    json!({"repositoryName": name}),
                )
                .await,
            )?;
        } else {
            api.call(
                "ecr",
                "PutLifecyclePolicy",
                json!({"repositoryName": name, "lifecyclePolicyText": text}),
            )
            .await
            .map_err(ecr)?;
        }
    }
    if old["RepositoryPolicyText"] != new["RepositoryPolicyText"] {
        let policy = &new["RepositoryPolicyText"];
        if policy.is_null() {
            gone(
                "Ecr",
                api.call(
                    "ecr",
                    "DeleteRepositoryPolicy",
                    json!({"repositoryName": name}),
                )
                .await,
            )?;
        } else {
            let policy = match policy {
                Value::String(s) => s.clone(),
                v => v.to_string(),
            };
            api.call(
                "ecr",
                "SetRepositoryPolicy",
                json!({"repositoryName": name, "policyText": policy}),
            )
            .await
            .map_err(ecr)?;
        }
    }
    Ok(())
}

#[async_trait::async_trait]
impl Handler for Repository {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["RepositoryName"] {
            Value::Null => api.name(200).to_ascii_lowercase(),
            v => text(v),
        };
        let mut body = json!({ "repositoryName": name });
        if !props["ImageTagMutability"].is_null() {
            body["imageTagMutability"] = props["ImageTagMutability"].clone();
        }
        if !props["ImageScanningConfiguration"].is_null() {
            body["imageScanningConfiguration"] = json!({"scanOnPush":
                boolean(&props["ImageScanningConfiguration"]["ScanOnPush"])});
        }
        if let Some(e) = props["EncryptionConfiguration"].as_object() {
            let mut c = json!({"encryptionType": e.get("EncryptionType")});
            if let Some(k) = e.get("KmsKey") {
                c["kmsKey"] = k.clone();
            }
            body["encryptionConfiguration"] = c;
        }
        let tags = tags(api, &props["Tags"]);
        if !tags.is_empty() {
            body["tags"] = tag_list(&tags);
        }
        let repository = match api.call("ecr", "CreateRepository", body).await {
            Ok(out) => out["repository"].clone(),
            // Made by this resource before an interruption.
            Err(e) if e.kind == ErrorKind::AlreadyExists && api.0.resumed => {
                let listed = api
                    .call("ecr", "DescribeRepositories", json!({}))
                    .await
                    .map_err(ecr)?;
                let same =
                    list(&listed["repositories"]).find(|r| r["repositoryName"] == name.as_str());
                same.cloned().ok_or_else(|| ecr(e))?
            }
            Err(e) => return Err(ecr(e)),
        };
        let made = Physical {
            id: name.clone(),
            attributes: json!({
                "Arn": repository["repositoryArn"],
                "RepositoryUri": repository["repositoryUri"],
            }),
            data: Value::Null,
        };
        policies(api, &name, &Value::Null, props)
            .await
            .map_err(|e| e.with_physical(made.clone()))?;
        Ok(made)
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        if tags(api, &old["Tags"]) != tags(api, &new["Tags"]) {
            return Err(StackError::new(
                "MCLE stacks do not change the tags of a repository",
            ));
        }
        policies(api, &current.id, old, new).await?;
        Ok(current.clone())
    }
    async fn delete(
        &self,
        api: &Api<'_>,
        current: &Physical,
        props: &Value,
    ) -> Result<(), StackError> {
        gone(
            "Ecr",
            api.call(
                "ecr",
                "DeleteRepository",
                json!({"repositoryName": current.id, "force": boolean(&props["EmptyOnDelete"])}),
            )
            .await,
        )
    }
}
