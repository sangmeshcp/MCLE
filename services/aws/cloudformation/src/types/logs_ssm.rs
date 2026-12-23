use super::*;

fn logs(e: CloudError) -> StackError {
    failed("CloudWatchLogs", e)
}

pub static LOG_GROUP: TypeDef = TypeDef {
    name: "AWS::Logs::LogGroup",
    props: &[
        p("LogGroupName", Kind::Str).fixed(),
        p("RetentionInDays", Kind::Num),
        p("Tags", TAGS),
    ],
    attributes: &["Arn"],
    handler: &LogGroup,
};

struct LogGroup;

async fn retention(api: &Api<'_>, name: &str, days: &Value) -> Result<(), StackError> {
    let (op, mut body) = if days.is_null() {
        ("DeleteRetentionPolicy", json!({}))
    } else {
        (
            "PutRetentionPolicy",
            json!({"retentionInDays": number(days)}),
        )
    };
    body["logGroupName"] = json!(name);
    api.call("logs", op, body).await.map(drop).map_err(logs)
}

fn tag_map(tags: Vec<(String, String)>) -> Value {
    Value::Object(tags.into_iter().map(|(k, v)| (k, json!(v))).collect())
}

#[async_trait::async_trait]
impl Handler for LogGroup {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["LogGroupName"] {
            Value::Null => api.name(512),
            v => text(v),
        };
        let listed = api
            .call(
                "logs",
                "DescribeLogGroups",
                json!({ "logGroupNamePrefix": name }),
            )
            .await
            .map_err(logs)?;
        let found = list(&listed["logGroups"]).any(|g| g["logGroupName"] == name.as_str());
        claim(api, found, "AWS::Logs::LogGroup", &name)?;
        if !found {
            let mut body = json!({ "logGroupName": name });
            let tags = tags(api, &props["Tags"]);
            if !tags.is_empty() {
                body["tags"] = tag_map(tags);
            }
            api.call("logs", "CreateLogGroup", body)
                .await
                .map_err(logs)?;
        }
        let made = Physical {
            attributes: json!({"Arn": format!(
                "arn:aws:logs:{}:{}:log-group:{name}:*", api.region(), api.account())}),
            id: name.clone(),
            data: Value::Null,
        };
        if !props["RetentionInDays"].is_null() {
            retention(api, &name, &props["RetentionInDays"])
                .await
                .map_err(|e| e.with_physical(made.clone()))?;
        }
        Ok(made)
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        if old["RetentionInDays"] != new["RetentionInDays"] {
            retention(api, &current.id, &new["RetentionInDays"]).await?;
        }
        if old["Tags"] != new["Tags"] {
            let after = tags(api, &new["Tags"]);
            kept("UntagLogGroup", &tags(api, &old["Tags"]), &after)?;
            api.call(
                "logs",
                "TagLogGroup",
                json!({"logGroupName": current.id, "tags": tag_map(after)}),
            )
            .await
            .map_err(logs)?;
        }
        Ok(current.clone())
    }
    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "CloudWatchLogs",
            api.call(
                "logs",
                "DeleteLogGroup",
                json!({"logGroupName": current.id}),
            )
            .await,
        )
    }
}

pub static PARAMETER: TypeDef = TypeDef {
    name: "AWS::SSM::Parameter",
    props: &[
        p("Name", Kind::Str).fixed(),
        p("Type", Kind::Enum(&["String", "StringList"])).req(),
        p("Value", Kind::Str).req(),
        p("Description", Kind::Str),
        p("AllowedPattern", Kind::Str),
        p(
            "Tier",
            Kind::Enum(&["Standard", "Advanced", "Intelligent-Tiering"]),
        ),
        p("Tags", Kind::Json),
    ],
    attributes: &["Type", "Value"],
    handler: &Parameter,
};

struct Parameter;

fn ssm(e: CloudError) -> StackError {
    failed("SSM", e)
}

/// The resource's tag map over the stack's tags.
fn parameter_tags(api: &Api<'_>, own: &Value) -> Vec<(String, String)> {
    let own: Vec<Value> = own
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| json!({"Key": k, "Value": v}))
        .collect();
    tags(api, &Value::Array(own))
}

async fn put(api: &Api<'_>, name: &str, props: &Value, overwrite: bool) -> Result<(), StackError> {
    let mut body = json!({"Name": name, "Type": props["Type"], "Value": text(&props["Value"])});
    for k in ["Description", "AllowedPattern", "Tier"] {
        if !props[k].is_null() {
            body[k] = props[k].clone();
        }
    }
    let tags = parameter_tags(api, &props["Tags"]);
    if overwrite {
        body["Overwrite"] = json!(true);
    } else if !tags.is_empty() {
        body["Tags"] = tag_list(&tags);
    }
    api.call("ssm", "PutParameter", body)
        .await
        .map(drop)
        .map_err(ssm)
}

fn parameter(name: &str, props: &Value) -> Physical {
    Physical {
        id: name.to_string(),
        attributes: json!({"Type": props["Type"], "Value": text(&props["Value"])}),
        data: Value::Null,
    }
}

#[async_trait::async_trait]
impl Handler for Parameter {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["Name"] {
            Value::Null => format!("CFN-{}", api.name(200)),
            v => text(v),
        };
        let found = exists(
            "SSM",
            api.call("ssm", "GetParameter", json!({ "Name": name }))
                .await,
        )?;
        claim(api, found.is_some(), "AWS::SSM::Parameter", &name)?;
        put(api, &name, props, found.is_some()).await?;
        Ok(parameter(&name, props))
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let (before, after) = (
            parameter_tags(api, &old["Tags"]),
            parameter_tags(api, &new["Tags"]),
        );
        put(api, &current.id, new, true).await?;
        if before != after {
            let dropped: Vec<&String> = before
                .iter()
                .filter(|(k, _)| after.iter().all(|(x, _)| x != k))
                .map(|(k, _)| k)
                .collect();
            let target = json!({"ResourceType": "Parameter", "ResourceId": current.id});
            if !dropped.is_empty() {
                let mut body = target.clone();
                body["TagKeys"] = json!(dropped);
                api.call("ssm", "RemoveTagsFromResource", body)
                    .await
                    .map_err(ssm)?;
            }
            if !after.is_empty() {
                let mut body = target;
                body["Tags"] = tag_list(&after);
                api.call("ssm", "AddTagsToResource", body)
                    .await
                    .map_err(ssm)?;
            }
        }
        Ok(parameter(&current.id, new))
    }
    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "SSM",
            api.call("ssm", "DeleteParameter", json!({"Name": current.id}))
                .await,
        )
    }
}
