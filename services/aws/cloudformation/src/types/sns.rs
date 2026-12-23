use super::*;

const SUBSCRIBED: &[Prop] = &[
    p("Protocol", Kind::Str).req(),
    p("Endpoint", Kind::Str).req(),
];
const TOPIC_ATTRIBUTES: &[&str] = &[
    "DisplayName",
    "ContentBasedDeduplication",
    "KmsMasterKeyId",
    "SignatureVersion",
    "TracingConfig",
];

pub static TOPIC: TypeDef = TypeDef {
    name: "AWS::SNS::Topic",
    props: &[
        p("TopicName", Kind::Str).fixed(),
        p("FifoTopic", Kind::Bool).fixed(),
        p("DisplayName", Kind::Str),
        p("ContentBasedDeduplication", Kind::Bool),
        p("KmsMasterKeyId", Kind::Str),
        p("SignatureVersion", Kind::Str),
        p("TracingConfig", Kind::Enum(&["PassThrough", "Active"])),
        p("Subscription", Kind::List(&Kind::Struct(SUBSCRIBED))),
        p("Tags", TAGS),
    ],
    attributes: &["TopicArn", "TopicName"],
    handler: &Topic,
};

struct Topic;

fn arn(api: &Api<'_>, name: &str) -> String {
    format!("arn:aws:sns:{}:{}:{name}", api.region(), api.account())
}

fn physical(arn: &str) -> Physical {
    Physical {
        id: arn.to_string(),
        attributes: json!({"TopicArn": arn, "TopicName": arn.rsplit(':').next()}),
        data: Value::Null,
    }
}

async fn set_attribute(
    api: &Api<'_>,
    topic: &str,
    name: &str,
    value: &str,
) -> Result<Value, CloudError> {
    api.call(
        "sns",
        "SetTopicAttributes",
        json!({"TopicArn": topic, "AttributeName": name, "AttributeValue": value}),
    )
    .await
}

async fn subscribe(api: &Api<'_>, topic: &str, s: &Value) -> Result<(), StackError> {
    api.call(
        "sns",
        "Subscribe",
        json!({"TopicArn": topic, "Protocol": s["Protocol"], "Endpoint": s["Endpoint"]}),
    )
    .await
    .map(drop)
    .map_err(|e| failed("SNS", e))
}

async fn unsubscribe(api: &Api<'_>, topic: &str, s: &Value) -> Result<(), StackError> {
    let listed = api
        .call(
            "sns",
            "ListSubscriptionsByTopic",
            json!({"TopicArn": topic}),
        )
        .await
        .map_err(|e| failed("SNS", e))?;
    let found = match &listed["Subscriptions"]["member"] {
        Value::Null => &listed["Subscriptions"],
        members => members,
    };
    let found: Vec<&Value> = match found {
        Value::Array(a) => a.iter().collect(),
        Value::Object(_) => vec![found],
        _ => Vec::new(),
    };
    for x in found {
        if x["Protocol"] == s["Protocol"] && x["Endpoint"] == s["Endpoint"] {
            gone(
                "SNS",
                api.call(
                    "sns",
                    "Unsubscribe",
                    json!({"SubscriptionArn": x["SubscriptionArn"]}),
                )
                .await,
            )?;
        }
    }
    Ok(())
}

#[async_trait::async_trait]
impl Handler for Topic {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let fifo = boolean(&props["FifoTopic"]);
        let name = match &props["TopicName"] {
            Value::Null if fifo => format!("{}.fifo", api.name(250)),
            Value::Null => api.name(256),
            v => text(v),
        };
        let found = exists(
            "SNS",
            api.call(
                "sns",
                "GetTopicAttributes",
                json!({"TopicArn": arn(api, &name)}),
            )
            .await,
        )?;
        claim(api, found.is_some(), "AWS::SNS::Topic", &name)?;
        let mut attributes = Map::new();
        if fifo {
            attributes.insert("FifoTopic".into(), json!("true"));
        }
        for k in TOPIC_ATTRIBUTES {
            if !props[*k].is_null() {
                attributes.insert((*k).into(), json!(text(&props[*k])));
            }
        }
        let mut body = json!({"Name": name});
        if !attributes.is_empty() {
            body["Attributes"] = Value::Object(attributes);
        }
        let tags = tags(api, &props["Tags"]);
        if !tags.is_empty() {
            body["Tags"] = tag_list(&tags);
        }
        api.call("sns", "CreateTopic", body)
            .await
            .map_err(|e| failed("SNS", e))?;
        let made = physical(&arn(api, &name));
        for s in list(&props["Subscription"]) {
            subscribe(api, &made.id, s)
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
        for k in TOPIC_ATTRIBUTES {
            if old[*k] != new[*k] {
                set_attribute(api, &current.id, k, &text(&new[*k]))
                    .await
                    .map_err(|e| failed("SNS", e))?;
            }
        }
        for s in list(&old["Subscription"]) {
            if list(&new["Subscription"]).all(|x| x != s) {
                unsubscribe(api, &current.id, s).await?;
            }
        }
        for s in list(&new["Subscription"]) {
            if list(&old["Subscription"]).all(|x| x != s) {
                subscribe(api, &current.id, s).await?;
            }
        }
        if old["Tags"] != new["Tags"] {
            let before = super::tags(api, &old["Tags"]);
            let tags = tags(api, &new["Tags"]);
            kept("UntagResource", &before, &tags)?;
            api.call(
                "sns",
                "TagResource",
                json!({"ResourceArn": current.id, "Tags": tag_list(&tags)}),
            )
            .await
            .map_err(|e| failed("SNS", e))?;
        }
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "SNS",
            api.call("sns", "DeleteTopic", json!({"TopicArn": current.id}))
                .await,
        )
    }
}

pub static TOPIC_POLICY: TypeDef = TypeDef {
    name: "AWS::SNS::TopicPolicy",
    props: &[
        p("Topics", Kind::List(&Kind::Str)).req(),
        p("PolicyDocument", Kind::Json).req(),
    ],
    attributes: &["Id"],
    handler: &TopicPolicy,
};

struct TopicPolicy;

const DEFAULT_POLICY: &str =
    r#"{"Version":"2008-10-17","Id":"__default_policy_ID","Statement":[]}"#;

async fn put(api: &Api<'_>, id: String, props: &Value) -> Result<Physical, StackError> {
    let policy = match &props["PolicyDocument"] {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    for topic in list(&props["Topics"]) {
        set_attribute(api, &text(topic), "Policy", &policy)
            .await
            .map_err(|e| failed("SNS", e))?;
    }
    Ok(Physical {
        attributes: json!({ "Id": id }),
        id,
        data: Value::Null,
    })
}

#[async_trait::async_trait]
impl Handler for TopicPolicy {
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
        for topic in list(&old["Topics"]) {
            if list(&new["Topics"]).all(|t| t != topic) {
                gone(
                    "SNS",
                    set_attribute(api, &text(topic), "Policy", DEFAULT_POLICY).await,
                )?;
            }
        }
        put(api, current.id.clone(), new).await
    }
    async fn delete(&self, api: &Api<'_>, _: &Physical, props: &Value) -> Result<(), StackError> {
        for topic in list(&props["Topics"]) {
            gone(
                "SNS",
                set_attribute(api, &text(topic), "Policy", DEFAULT_POLICY).await,
            )?;
        }
        Ok(())
    }
}

const SUBSCRIPTION_ATTRIBUTES: &[&str] = &[
    "RawMessageDelivery",
    "FilterPolicy",
    "FilterPolicyScope",
    "RedrivePolicy",
    "DeliveryPolicy",
    "SubscriptionRoleArn",
];

pub static SUBSCRIPTION: TypeDef = TypeDef {
    name: "AWS::SNS::Subscription",
    props: &[
        p("TopicArn", Kind::Str).req().fixed(),
        p("Protocol", Kind::Str).req().fixed(),
        p("Endpoint", Kind::Str).fixed(),
        p("RawMessageDelivery", Kind::Bool),
        p("FilterPolicy", Kind::Json),
        p(
            "FilterPolicyScope",
            Kind::Enum(&["MessageAttributes", "MessageBody"]),
        ),
        p("RedrivePolicy", Kind::Json),
        p("DeliveryPolicy", Kind::Json),
        p("SubscriptionRoleArn", Kind::Str),
    ],
    attributes: &["Arn"],
    handler: &Subscription,
};

struct Subscription;

#[async_trait::async_trait]
impl Handler for Subscription {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let attributes: Map<String, Value> = SUBSCRIPTION_ATTRIBUTES
            .iter()
            .filter(|k| !props[**k].is_null())
            .map(|k| ((*k).to_string(), json!(text(&props[*k]))))
            .collect();
        let mut body = json!({
            "TopicArn": props["TopicArn"],
            "Protocol": props["Protocol"],
            "Endpoint": props["Endpoint"],
            "ReturnSubscriptionArn": true,
        });
        if !attributes.is_empty() {
            body["Attributes"] = Value::Object(attributes);
        }
        let out = api
            .call("sns", "Subscribe", body)
            .await
            .map_err(|e| failed("SNS", e))?;
        let arn = text(&out["SubscriptionArn"]);
        Ok(Physical {
            attributes: json!({ "Arn": arn }),
            id: arn,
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
        for k in SUBSCRIPTION_ATTRIBUTES {
            if old[*k] != new[*k] {
                api.call(
                    "sns",
                    "SetSubscriptionAttributes",
                    json!({"SubscriptionArn": current.id, "AttributeName": k, "AttributeValue": text(&new[*k])}),
                )
                .await
                .map_err(|e| failed("SNS", e))?;
            }
        }
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "SNS",
            api.call("sns", "Unsubscribe", json!({"SubscriptionArn": current.id}))
                .await,
        )
    }
}
