use super::*;

const ATTRIBUTE: &[Prop] = &[
    p("AttributeName", Kind::Str).req(),
    p("AttributeType", Kind::Enum(&["S", "N", "B"])).req(),
];
const KEY: &[Prop] = &[
    p("AttributeName", Kind::Str).req(),
    p("KeyType", Kind::Enum(&["HASH", "RANGE"])).req(),
];
const PROJECTION: &[Prop] = &[
    p(
        "ProjectionType",
        Kind::Enum(&["ALL", "KEYS_ONLY", "INCLUDE"]),
    ),
    p("NonKeyAttributes", Kind::List(&Kind::Str)),
];
const THROUGHPUT: &[Prop] = &[
    p("ReadCapacityUnits", Kind::Num).req(),
    p("WriteCapacityUnits", Kind::Num).req(),
];
const GSI: &[Prop] = &[
    p("IndexName", Kind::Str).req(),
    p("KeySchema", Kind::List(&Kind::Struct(KEY))).req(),
    p("Projection", Kind::Struct(PROJECTION)).req(),
    p("ProvisionedThroughput", Kind::Struct(THROUGHPUT)),
];
const LSI: &[Prop] = &[
    p("IndexName", Kind::Str).req(),
    p("KeySchema", Kind::List(&Kind::Struct(KEY))).req(),
    p("Projection", Kind::Struct(PROJECTION)).req(),
];
const STREAM: &[Prop] = &[p(
    "StreamViewType",
    Kind::Enum(&["KEYS_ONLY", "NEW_IMAGE", "OLD_IMAGE", "NEW_AND_OLD_IMAGES"]),
)
.req()];
const TTL: &[Prop] = &[
    p("AttributeName", Kind::Str),
    p("Enabled", Kind::Bool).req(),
];
const PITR: &[Prop] = &[p("PointInTimeRecoveryEnabled", Kind::Bool)];

pub static TABLE: TypeDef = TypeDef {
    name: "AWS::DynamoDB::Table",
    props: &[
        p("TableName", Kind::Str).fixed(),
        p("KeySchema", Kind::List(&Kind::Struct(KEY))).req().fixed(),
        p("AttributeDefinitions", Kind::List(&Kind::Struct(ATTRIBUTE))),
        p(
            "BillingMode",
            Kind::Enum(&["PROVISIONED", "PAY_PER_REQUEST"]),
        ),
        p("ProvisionedThroughput", Kind::Struct(THROUGHPUT)),
        p("GlobalSecondaryIndexes", Kind::List(&Kind::Struct(GSI))),
        p("LocalSecondaryIndexes", Kind::List(&Kind::Struct(LSI))).fixed(),
        p("StreamSpecification", Kind::Struct(STREAM)),
        p("TimeToLiveSpecification", Kind::Struct(TTL)),
        p("PointInTimeRecoverySpecification", Kind::Struct(PITR)),
        p("DeletionProtectionEnabled", Kind::Bool),
        p(
            "TableClass",
            Kind::Enum(&["STANDARD", "STANDARD_INFREQUENT_ACCESS"]),
        ),
        p("Tags", TAGS),
    ],
    attributes: &["Arn", "StreamArn"],
    handler: &Table,
};

struct Table;

fn numbers(v: &Value) -> Value {
    match v.as_object() {
        Some(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), number(v))).collect()),
        None => v.clone(),
    }
}

fn index(v: &Value) -> Value {
    let mut out = v.clone();
    if let Some(t) = v.get("ProvisionedThroughput") {
        out["ProvisionedThroughput"] = numbers(t);
    }
    out
}

async fn describe(api: &Api<'_>, name: &str) -> Result<Physical, StackError> {
    let out = api
        .call("dynamodb", "DescribeTable", json!({ "TableName": name }))
        .await
        .map_err(|e| failed("DynamoDb", e))?;
    Ok(Physical {
        id: name.to_string(),
        attributes: json!({
            "Arn": out["Table"]["TableArn"],
            "StreamArn": out["Table"]["LatestStreamArn"],
        }),
        data: Value::Null,
    })
}

/// Time to live and point-in-time recovery have their own operations.
async fn settings(api: &Api<'_>, name: &str, old: &Value, new: &Value) -> Result<(), StackError> {
    let ttl = &new["TimeToLiveSpecification"];
    let before = &old["TimeToLiveSpecification"];
    if ttl != before {
        let enabled = boolean(&ttl["Enabled"]);
        let attribute = match &ttl["AttributeName"] {
            Value::Null => &before["AttributeName"],
            v => v,
        };
        if enabled || boolean(&before["Enabled"]) {
            api.call(
                "dynamodb",
                "UpdateTimeToLive",
                json!({"TableName": name, "TimeToLiveSpecification": {"AttributeName": attribute, "Enabled": enabled}}),
            )
            .await
            .map_err(|e| failed("DynamoDb", e))?;
        }
    }
    let pitr =
        |v: &Value| boolean(&v["PointInTimeRecoverySpecification"]["PointInTimeRecoveryEnabled"]);
    if pitr(old) != pitr(new) {
        api.call(
            "dynamodb",
            "UpdateContinuousBackups",
            json!({"TableName": name, "PointInTimeRecoverySpecification": {"PointInTimeRecoveryEnabled": pitr(new)}}),
        )
        .await
        .map_err(|e| failed("DynamoDb", e))?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl Handler for Table {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["TableName"] {
            Value::Null => api.name(255),
            v => text(v),
        };
        let found = exists(
            "DynamoDb",
            api.call("dynamodb", "DescribeTable", json!({ "TableName": name }))
                .await,
        )?;
        claim(api, found.is_some(), "AWS::DynamoDB::Table", &name)?;
        if found.is_none() {
            let mut body = json!({"TableName": name, "KeySchema": props["KeySchema"]});
            for k in ["AttributeDefinitions", "BillingMode", "TableClass"] {
                if !props[k].is_null() {
                    body[k] = props[k].clone();
                }
            }
            if !props["ProvisionedThroughput"].is_null() {
                body["ProvisionedThroughput"] = numbers(&props["ProvisionedThroughput"]);
            }
            for k in ["GlobalSecondaryIndexes", "LocalSecondaryIndexes"] {
                if !props[k].is_null() {
                    body[k] = list(&props[k]).map(index).collect();
                }
            }
            if !props["StreamSpecification"].is_null() {
                body["StreamSpecification"] = json!({"StreamEnabled": true, "StreamViewType": props["StreamSpecification"]["StreamViewType"]});
            }
            if !props["DeletionProtectionEnabled"].is_null() {
                body["DeletionProtectionEnabled"] =
                    json!(boolean(&props["DeletionProtectionEnabled"]));
            }
            let tags = tags(api, &props["Tags"]);
            if !tags.is_empty() {
                body["Tags"] = tag_list(&tags);
            }
            api.call("dynamodb", "CreateTable", body)
                .await
                .map_err(|e| failed("DynamoDb", e))?;
        }
        let made = describe(api, &name).await?;
        settings(api, &name, &Value::Null, props)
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
        let name = &current.id;
        let changed = |k: &str| old[k] != new[k];
        kept(
            "UntagResource",
            &tags(api, &old["Tags"]),
            &tags(api, &new["Tags"]),
        )?;
        let mut body = json!({ "TableName": name });
        if changed("BillingMode") {
            body["BillingMode"] = match &new["BillingMode"] {
                Value::Null => json!("PROVISIONED"),
                v => v.clone(),
            };
        }
        if changed("ProvisionedThroughput") && !new["ProvisionedThroughput"].is_null() {
            body["ProvisionedThroughput"] = numbers(&new["ProvisionedThroughput"]);
        }
        if changed("TableClass") {
            body["TableClass"] = match &new["TableClass"] {
                Value::Null => json!("STANDARD"),
                v => v.clone(),
            };
        }
        if changed("DeletionProtectionEnabled") {
            body["DeletionProtectionEnabled"] = json!(boolean(&new["DeletionProtectionEnabled"]));
        }
        if changed("StreamSpecification") {
            if !old["StreamSpecification"].is_null() && !new["StreamSpecification"].is_null() {
                return Err(StackError::new(
                    "Table already has an enabled stream; remove StreamSpecification first",
                ));
            }
            body["StreamSpecification"] = if new["StreamSpecification"].is_null() {
                json!({"StreamEnabled": false})
            } else {
                json!({"StreamEnabled": true, "StreamViewType": new["StreamSpecification"]["StreamViewType"]})
            };
        }
        if changed("AttributeDefinitions") {
            body["AttributeDefinitions"] = new["AttributeDefinitions"].clone();
        }
        let same = |a: &Value, b: &Value| a["IndexName"] == b["IndexName"];
        let mut updates: Vec<Value> = list(&old["GlobalSecondaryIndexes"])
            .filter(|a| list(&new["GlobalSecondaryIndexes"]).all(|b| *a != b))
            .map(|a| json!({"Delete": {"IndexName": a["IndexName"]}}))
            .collect();
        let replaced = list(&new["GlobalSecondaryIndexes"])
            .filter(|b| list(&old["GlobalSecondaryIndexes"]).any(|a| same(a, b) && a != *b))
            .count();
        if replaced > 0 {
            return Err(StackError::new(
                "Cannot update GSI's properties other than throughput; rename the index instead",
            ));
        }
        updates.extend(
            list(&new["GlobalSecondaryIndexes"])
                .filter(|b| list(&old["GlobalSecondaryIndexes"]).all(|a| !same(a, b)))
                .map(|b| json!({"Create": index(b)})),
        );
        if !updates.is_empty() {
            body["GlobalSecondaryIndexUpdates"] = Value::Array(updates);
        }
        if body.as_object().is_some_and(|o| o.len() > 1) {
            api.call("dynamodb", "UpdateTable", body)
                .await
                .map_err(|e| failed("DynamoDb", e))?;
        }
        settings(api, name, old, new).await?;
        if changed("Tags") {
            api.call(
                "dynamodb",
                "TagResource",
                json!({"ResourceArn": current.attributes["Arn"], "Tags": tag_list(&tags(api, &new["Tags"]))}),
            )
            .await
            .map_err(|e| failed("DynamoDb", e))?;
        }
        describe(api, name).await
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "DynamoDb",
            api.call(
                "dynamodb",
                "DeleteTable",
                json!({ "TableName": current.id }),
            )
            .await,
        )
    }
}
