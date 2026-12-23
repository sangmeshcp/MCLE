use super::*;

/// Attributes with the value AWS gives them when a template drops them again.
const ATTRIBUTES: &[(&str, &str)] = &[
    ("DelaySeconds", "0"),
    ("MaximumMessageSize", "262144"),
    ("MessageRetentionPeriod", "345600"),
    ("ReceiveMessageWaitTimeSeconds", "0"),
    ("VisibilityTimeout", "30"),
    ("RedrivePolicy", ""),
    ("RedriveAllowPolicy", ""),
    ("ContentBasedDeduplication", "false"),
    ("DeduplicationScope", "queue"),
    ("FifoThroughputLimit", "perQueue"),
    ("KmsMasterKeyId", ""),
    ("KmsDataKeyReusePeriodSeconds", "300"),
    ("SqsManagedSseEnabled", "true"),
];

pub static QUEUE: TypeDef = TypeDef {
    name: "AWS::SQS::Queue",
    props: &[
        p("QueueName", Kind::Str).fixed(),
        p("FifoQueue", Kind::Bool).fixed(),
        p("DelaySeconds", Kind::Num),
        p("MaximumMessageSize", Kind::Num),
        p("MessageRetentionPeriod", Kind::Num),
        p("ReceiveMessageWaitTimeSeconds", Kind::Num),
        p("VisibilityTimeout", Kind::Num),
        p("RedrivePolicy", Kind::Json),
        p("RedriveAllowPolicy", Kind::Json),
        p("ContentBasedDeduplication", Kind::Bool),
        p("DeduplicationScope", Kind::Enum(&["queue", "messageGroup"])),
        p(
            "FifoThroughputLimit",
            Kind::Enum(&["perQueue", "perMessageGroupId"]),
        ),
        p("KmsMasterKeyId", Kind::Str),
        p("KmsDataKeyReusePeriodSeconds", Kind::Num),
        p("SqsManagedSseEnabled", Kind::Bool),
        p("Tags", TAGS),
    ],
    attributes: &["Arn", "QueueName", "QueueUrl"],
    handler: &Queue,
};

struct Queue;

fn physical(api: &Api<'_>, url: &str) -> Physical {
    let name = url.rsplit('/').next().unwrap_or_default();
    Physical {
        id: url.to_string(),
        attributes: json!({
            "Arn": format!("arn:aws:sqs:{}:{}:{name}", api.region(), api.account()),
            "QueueName": name,
            "QueueUrl": url,
        }),
        data: Value::Null,
    }
}

#[async_trait::async_trait]
impl Handler for Queue {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let fifo = boolean(&props["FifoQueue"]);
        let name = match &props["QueueName"] {
            Value::Null if fifo => format!("{}.fifo", api.name(75)),
            Value::Null => api.name(80),
            v => text(v),
        };
        let found = exists(
            "SQS",
            api.call("sqs", "GetQueueUrl", json!({ "QueueName": name }))
                .await,
        )?;
        claim(api, found.is_some(), "AWS::SQS::Queue", &name)?;
        let mut attributes = Map::new();
        if fifo {
            attributes.insert("FifoQueue".into(), json!("true"));
        }
        for (k, _) in ATTRIBUTES {
            if !props[*k].is_null() {
                attributes.insert((*k).into(), json!(text(&props[*k])));
            }
        }
        let tags: Map<String, Value> = tags(api, &props["Tags"])
            .into_iter()
            .map(|(k, v)| (k, json!(v)))
            .collect();
        let mut body = json!({"QueueName": name, "Attributes": attributes});
        if !tags.is_empty() {
            body["tags"] = Value::Object(tags);
        }
        let out = api
            .call("sqs", "CreateQueue", body)
            .await
            .map_err(|e| failed("SQS", e))?;
        Ok(physical(api, &text(&out["QueueUrl"])))
    }

    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        let attributes: Map<String, Value> = ATTRIBUTES
            .iter()
            .filter(|(k, _)| old[*k] != new[*k])
            .map(|(k, default)| {
                let v = match &new[*k] {
                    Value::Null => default.to_string(),
                    v => text(v),
                };
                ((*k).to_string(), json!(v))
            })
            .collect();
        if !attributes.is_empty() {
            api.call(
                "sqs",
                "SetQueueAttributes",
                json!({"QueueUrl": current.id, "Attributes": attributes}),
            )
            .await
            .map_err(|e| failed("SQS", e))?;
        }
        let after = tags(api, &new["Tags"]);
        kept("UntagQueue", &tags(api, &old["Tags"]), &after)?;
        if !after.is_empty() {
            let tags: Map<String, Value> = after.into_iter().map(|(k, v)| (k, json!(v))).collect();
            api.call(
                "sqs",
                "TagQueue",
                json!({"QueueUrl": current.id, "Tags": tags}),
            )
            .await
            .map_err(|e| failed("SQS", e))?;
        }
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "SQS",
            api.call("sqs", "DeleteQueue", json!({ "QueueUrl": current.id }))
                .await,
        )
    }
}

pub static QUEUE_POLICY: TypeDef = TypeDef {
    name: "AWS::SQS::QueuePolicy",
    props: &[
        p("Queues", Kind::List(&Kind::Str)).req(),
        p("PolicyDocument", Kind::Json).req(),
    ],
    attributes: &["Id"],
    handler: &QueuePolicy,
};

struct QueuePolicy;

async fn set(api: &Api<'_>, url: &str, policy: &str) -> Result<Value, CloudError> {
    api.call(
        "sqs",
        "SetQueueAttributes",
        json!({"QueueUrl": url, "Attributes": {"Policy": policy}}),
    )
    .await
}

async fn put(api: &Api<'_>, id: String, props: &Value) -> Result<Physical, StackError> {
    let policy = match &props["PolicyDocument"] {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    for url in list(&props["Queues"]) {
        set(api, &text(url), &policy)
            .await
            .map_err(|e| failed("SQS", e))?;
    }
    Ok(Physical {
        attributes: json!({ "Id": id }),
        id,
        data: Value::Null,
    })
}

#[async_trait::async_trait]
impl Handler for QueuePolicy {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        put(api, api.name(80), props).await
    }
    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        for url in list(&old["Queues"]) {
            if list(&new["Queues"]).all(|q| q != url) {
                gone("SQS", set(api, &text(url), "").await)?;
            }
        }
        put(api, current.id.clone(), new).await
    }
    async fn delete(&self, api: &Api<'_>, _: &Physical, props: &Value) -> Result<(), StackError> {
        for url in list(&props["Queues"]) {
            gone("SQS", set(api, &text(url), "").await)?;
        }
        Ok(())
    }
}
